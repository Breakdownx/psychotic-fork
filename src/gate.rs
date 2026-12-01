//! Watches Antigravity's own logs for the region gate's refusals, model
//! answers and the Google errors around them, for the status card.

use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// How far back a refusal still counts as "right now" on screen. Long enough to
/// still be there when a user hits the gate, swears, and goes looking for this
/// window; short enough that it is about this session rather than this morning.
pub const RECENT: Duration = Duration::from_secs(10 * 60);

/// How far back a model answer still counts as proof that the patch works.
/// Longer than `RECENT`: a working setup is quiet between messages, and a user
/// who opens the window after lunch should still see that it worked this
/// morning.
pub const ANSWER_RECENT: Duration = Duration::from_secs(12 * 60 * 60);

/// The whole of what the watcher knows.
#[derive(Debug, Clone, Default)]
pub struct View {
    /// The client's own log. `ago` is measured at the moment this was taken —
    /// the window adds its own elapsed time on top rather than being sent a
    /// fresh one every tick.
    pub seen: Option<crate::ls_log::Sighting>,
    /// The newest model answer in the client's log, the same way.
    pub answered: Option<crate::ls_log::Sighting>,
    /// The newest refusal over the same horizon as `answered`. `seen` stops at
    /// `RECENT`, and without this a refusal eleven minutes old that came *after*
    /// the last answer disappeared, and the answer before it turned the card
    /// green again - a claim about a route that was last seen failing.
    pub refused_long: Option<crate::ls_log::Sighting>,
    /// Google asking the account to verify itself, with the page to do it on.
    pub verify: Option<crate::ls_log::Verification>,
    /// Google out of capacity for the chosen model (503), inside `RECENT`.
    pub overloaded: Option<crate::ls_log::Overload>,
    /// The account's credentials refused (401), inside `RECENT`.
    pub unauthorized: Option<crate::ls_log::Sighting>,
    /// Google-side failures (503/429/500) over the answers' horizon, for the report.
    pub server_errors: Option<crate::ls_log::Sighting>,
    /// What the API answered in the refusals inside `RECENT`, each distinct
    /// answer once, newest first, aged like the rest.
    pub refusal_answers: Vec<(Duration, crate::ls_log::Refusal)>,
}

/// How often the logs are looked at. Each read is a `metadata` and, only when
/// the file grew, a bounded tail.
const TICK: Duration = Duration::from_secs(3);

/// How often the list of log files is rebuilt. Antigravity can be installed,
/// started or updated while this window is open, and each of those changes the
/// list — but none of them happens on a three-second scale.
const RELIST_EVERY: Duration = Duration::from_secs(60);

pub fn spawn_watch(tx: Sender<View>, wake: Box<dyn Fn() + Send>) {
    std::thread::Builder::new()
        .name("gate".to_string())
        .spawn(move || watch(tx, wake))
        .ok();
}

fn watch(tx: Sender<View>, wake: Box<dyn Fn() + Send>) {
    let mut shown = View::default();
    // The file list is walked, not watched: `%APPDATA%` and then the IDE's
    // per-launch `logs` folders. Once a minute, never on the tick.
    let mut logs = crate::ls_log::candidate_logs();
    let mut listed = Instant::now();
    let mut bytes = crate::ls_log::bytes_of(&logs);
    // The last real scan and when it was taken, so an age can be carried
    // forward without reading the file again.
    let mut found: Option<(crate::ls_log::Sighting, Instant)> = None;
    let mut answered: Option<(crate::ls_log::Sighting, Instant)> = None;
    let mut refused_long: Option<(crate::ls_log::Sighting, Instant)> = None;
    let mut verify: Option<(crate::ls_log::Verification, Instant)> = None;
    let mut overloaded: Option<(crate::ls_log::Overload, Instant)> = None;
    let mut server_errors: Option<(crate::ls_log::Sighting, Instant)> = None;
    let mut unauthorized: Option<(crate::ls_log::Sighting, Instant)> = None;
    let mut refusal_answers: Option<(Vec<(Duration, crate::ls_log::Refusal)>, Instant)> = None;
    // The first tick scans whatever is already there: a user who hits the gate
    // and *then* opens this window is the case this whole path exists for.
    let mut scan = true;

    loop {
        std::thread::sleep(TICK);

        if listed.elapsed() >= RELIST_EVERY {
            logs = crate::ls_log::candidate_logs();
            listed = Instant::now();
        }
        // A log that has not grown cannot have gained a refusal, so the tail is
        // only read when it has. Idle, this whole tick is one `metadata` per
        // file; the alternative was scanning a quarter-megabyte of glog every
        // three seconds for the lifetime of the window.
        let grew = {
            let now = crate::ls_log::bytes_of(&logs);
            let grew = now != bytes;
            bytes = now;
            grew
        };
        if grew || scan {
            scan = false;
            // A scan that finds nothing does not disprove what the last one
            // found. The tail read is bounded (`HISTORY_TAIL`), so a client
            // writing hard can push a refusal that is still inside `RECENT` out
            // of the bytes we look at - and flipping from "поймана" to "не
            // встречалась" on that is a positive claim about the part of the
            // file nobody read. Only time retires a sighting, below.
            let h = crate::ls_log::history(&logs, RECENT, ANSWER_RECENT);
            let at = Instant::now();
            found = h.refused_recent.map(|s| (s, at)).or(found);
            answered = h.answered.map(|s| (s, at)).or(answered);
            refused_long = h.refused.map(|s| (s, at)).or(refused_long);
            verify = h.verify.map(|v| (v, at)).or(verify);
            overloaded = h.overloaded.map(|o| (o, at)).or(overloaded);
            unauthorized = h.unauthorized.map(|s| (s, at)).or(unauthorized);
            server_errors = h.server_errors.map(|s| (s, at)).or(server_errors);
            if !h.refusal_answers.is_empty() {
                refusal_answers = Some((h.refusal_answers, at));
            }
        }

        let view = View {
            // Carried forward rather than re-read. `count` is as of the last
            // scan, which is exact whenever anything is happening — a client
            // that is hitting the gate is a client writing to its log — and at
            // worst counts one that has just aged out while it sits silent.
            seen: found.and_then(|(s, at)| {
                let ago = s.ago + at.elapsed();
                (ago <= RECENT).then_some(crate::ls_log::Sighting { ago, ..s })
            }),
            answered: answered.and_then(|(s, at)| {
                let ago = s.ago + at.elapsed();
                (ago <= ANSWER_RECENT).then_some(crate::ls_log::Sighting { ago, ..s })
            }),
            refused_long: refused_long.and_then(|(s, at)| {
                let ago = s.ago + at.elapsed();
                (ago <= ANSWER_RECENT).then_some(crate::ls_log::Sighting { ago, ..s })
            }),
            verify: verify.as_ref().and_then(|(v, at)| {
                let ago = v.ago + at.elapsed();
                (ago <= ANSWER_RECENT).then(|| crate::ls_log::Verification {
                    ago,
                    url: v.url.clone(),
                })
            }),
            overloaded: overloaded.as_ref().and_then(|(o, at)| {
                let ago = o.ago + at.elapsed();
                (ago <= RECENT).then(|| crate::ls_log::Overload { ago, ..o.clone() })
            }),
            unauthorized: unauthorized.and_then(|(s, at)| {
                let ago = s.ago + at.elapsed();
                (ago <= RECENT).then_some(crate::ls_log::Sighting { ago, ..s })
            }),
            server_errors: server_errors.and_then(|(s, at)| {
                let ago = s.ago + at.elapsed();
                (ago <= ANSWER_RECENT).then_some(crate::ls_log::Sighting { ago, ..s })
            }),
            refusal_answers: refusal_answers
                .as_ref()
                .map(|(list, at)| {
                    list.iter()
                        .map(|(ago, r)| (*ago + at.elapsed(), r.clone()))
                        .filter(|(ago, _)| *ago <= RECENT)
                        .collect()
                })
                .unwrap_or_default(),
        };
        if worth_sending(&view, &shown) {
            shown = view.clone();
            if tx.send(view).is_err() {
                return;
            }
            wake();
        }
    }
}

/// Whether the window is looking at something other than what it is showing.
///
/// `ago` grows by a tick every tick, so comparing it outright would wake the UI
/// three times a minute for ever. What matters is a refusal *newer* than the one
/// on screen, or a different number of them — the window ages its own copy in
/// between.
fn worth_sending(fresh: &View, shown: &View) -> bool {
    let newer =
        |a: Option<crate::ls_log::Sighting>, b: Option<crate::ls_log::Sighting>| match (a, b) {
            (Some(a), Some(b)) => a.count != b.count || a.ago < b.ago,
            (a, b) => a.is_some() != b.is_some(),
        };
    let verify_changed = match (&fresh.verify, &shown.verify) {
        (Some(a), Some(b)) => a.url != b.url || a.ago < b.ago,
        (a, b) => a.is_some() != b.is_some(),
    };
    let overload_changed = match (&fresh.overloaded, &shown.overloaded) {
        (Some(a), Some(b)) => a.count != b.count || a.ago < b.ago || a.model != b.model,
        (a, b) => a.is_some() != b.is_some(),
    };
    let answers_changed = fresh.refusal_answers.len() != shown.refusal_answers.len()
        || fresh
            .refusal_answers
            .iter()
            .zip(&shown.refusal_answers)
            .any(|((a_ago, a), (b_ago, b))| a != b || a_ago < b_ago);
    answers_changed
        || newer(fresh.seen, shown.seen)
        || newer(fresh.answered, shown.answered)
        || newer(fresh.refused_long, shown.refused_long)
        || newer(fresh.unauthorized, shown.unauthorized)
        || verify_changed
        || overload_changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ls_log::Sighting;

    fn seen(ago: u64, count: usize) -> Option<Sighting> {
        Some(Sighting {
            ago: Duration::from_secs(ago),
            count,
        })
    }

    /// A new answer from the API is news; the same one growing older is not.
    #[test]
    fn a_new_api_answer_wakes_the_window_and_an_older_one_does_not() {
        let answer = |status: &str| crate::ls_log::Refusal {
            call: "Запрос модели",
            code: Some(400),
            status: Some(status.into()),
            message: None,
            detected: None,
        };
        let shown = View {
            seen: seen(60, 1),
            refusal_answers: vec![(Duration::from_secs(60), answer("FAILED_PRECONDITION"))],
            ..View::default()
        };
        let aged = View {
            seen: seen(63, 1),
            refusal_answers: vec![(Duration::from_secs(63), answer("FAILED_PRECONDITION"))],
            ..View::default()
        };
        assert!(!worth_sending(&aged, &shown));
        let another = View {
            refusal_answers: vec![
                (Duration::from_secs(1), answer("PERMISSION_DENIED")),
                (Duration::from_secs(63), answer("FAILED_PRECONDITION")),
            ],
            ..aged.clone()
        };
        assert!(worth_sending(&another, &shown));
    }

    /// The tick must not wake the window just because time passed: the only
    /// news is a newer refusal, a different count, or one appearing/expiring.
    #[test]
    fn only_a_change_is_worth_waking_the_window_for() {
        let shown = View {
            seen: seen(120, 2),
            answered: None,
            refused_long: None,
            verify: None,
            overloaded: None,
            server_errors: None,
            unauthorized: None,
            refusal_answers: Vec::new(),
        };
        let older = View {
            seen: seen(123, 2),
            ..shown.clone()
        };
        assert!(
            !worth_sending(&older, &shown),
            "the same refusal, three seconds on"
        );
        let newer = View {
            seen: seen(4, 3),
            ..shown.clone()
        };
        assert!(worth_sending(&newer, &shown));
        let link = |ago: u64, url: &str| {
            Some(crate::ls_log::Verification {
                ago: Duration::from_secs(ago),
                url: url.to_string(),
            })
        };
        let asked = View {
            verify: link(10, "https://accounts.google.com/a"),
            ..shown.clone()
        };
        assert!(
            worth_sending(&asked, &shown),
            "a verification demand appeared"
        );
        let aged = View {
            verify: link(13, "https://accounts.google.com/a"),
            ..shown.clone()
        };
        assert!(
            !worth_sending(&aged, &asked),
            "the same demand, three seconds on"
        );
        let again = View {
            verify: link(2, "https://accounts.google.com/b"),
            ..shown.clone()
        };
        assert!(worth_sending(&again, &asked), "a fresh link");
        let expired = View {
            seen: None,
            ..shown.clone()
        };
        assert!(worth_sending(&expired, &shown));
        assert!(worth_sending(&shown, &expired));
        // A model answer appearing is news too - it is what turns the card green.
        let proved = View {
            answered: seen(5, 1),
            ..shown.clone()
        };
        assert!(worth_sending(&proved, &shown));
        assert!(!worth_sending(
            &View {
                answered: seen(8, 1),
                ..proved.clone()
            },
            &proved
        ));
    }
}

//! The switch layer: every capability the window can turn on or off, and the
//! one worker thread that does it.
//!
//! The console build expressed this as numbered menu items, each a script that
//! printed as it went. A switch needs three things a menu item never did: an
//! honest *enable*, an *undo* that is its exact mirror, and a read-only *state*
//! query so the switch can be drawn where the system actually is rather than
//! where the user last left it.
//!
//! ## What is load-bearing here
//!
//! The order of the steps, not the steps. Every sequence below is a documented
//! bug fix and is marked with the invariant it encodes:
//!
//! * **I20** — nothing may be re-patching while an unpatch runs, so both
//!   watchdogs stop first and are put back afterwards.
//! * **I39** — the legacy CA comes out *last*, after the patch is written.
//! * **I45** — an undo path has no fast exit. Every step runs, each is judged on
//!   its own, failures are collected. `?` between undo steps is the bug.
//!
//! ## Threading
//!
//! One worker, one queue, for everything that touches the system. Not for
//! tidiness: installing and removing the watchdog both drive the same image
//! name, and two patch runs race the same files. A second worker would
//! interleave them into a half-installed state.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::settings::Settings;
use crate::utils::is_admin;
use crate::{background, endpoint, legacy_proxy, patch_binary};

mod protocol;

pub use protocol::{AppManagementNote, Cap, CheckSummary, ClientVersion, Cmd, Event, InstallRow, Level, State, Status};

pub struct Worker {
    tx: Sender<Cmd>,
}

impl Worker {
    pub fn send(&self, cmd: Cmd) {
        // A closed worker means the app is going down; there is nothing useful
        // to do about it and nothing to tell the user.
        let _ = self.tx.send(cmd);
    }
}

/// Starts the worker. `wake` is called after every event so the UI thread
/// repaints — egui sleeps until something asks it not to.
pub fn spawn(events: Sender<Event>, wake: Box<dyn Fn() + Send>) -> Worker {
    let (tx, rx) = mpsc::channel::<Cmd>();
    std::thread::Builder::new()
        .name("ops".to_string())
        .spawn(move || run_worker(rx, events, wake))
        .ok();
    Worker { tx }
}

// ---------------------------------------------------------------------------
// The worker loop
// ---------------------------------------------------------------------------

struct Ctx {
    events: Sender<Event>,
    /// Shared with `Busy`, which lives on this thread only - hence `Rc`.
    wake: Rc<dyn Fn() + Send>,
    settings: Settings,
    /// What the last deep pass found, per install.
    ///
    /// A shallow refresh must not throw this away: reading a 150 MB binary is
    /// what makes the answer expensive, and without a memory every cheap refresh
    /// would blank the switch back to "not checked yet" — which reads as the
    /// patch having come undone.
    patched_seen: HashMap<PathBuf, bool>,
    /// The client versions the last deep pass read, per install - kept for the
    /// same reason as `patched_seen`: a cheap refresh shows them without
    /// starting `agy --version` again.
    versions_seen: HashMap<PathBuf, ClientVersion>,
    /// Installs the last deep pass found unsupported (`InstallRow::unsupported`).
    unsupported_seen: std::collections::HashSet<PathBuf>,
    /// Every install the last deep pass found - each copy, not one per kind as
    /// the rows - with its version. Taken by «Проверить» for its comparison.
    clients_found: Option<Vec<crate::client_check::Found>>,
    /// The last snapshot that was asked of the system.
    last: Option<Status>,
}

/// The busy marker of one command; clears it on drop (`Ctx::busy_with`). Holds
/// its own handles rather than borrowing `Ctx`, which the command needs `&mut`.
struct Busy {
    events: Sender<Event>,
    wake: Rc<dyn Fn() + Send>,
}

impl Drop for Busy {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Busy(None));
        (self.wake)();
    }
}

/// How much of the system a refresh is allowed to ask about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scan {
    /// Everything, including reading every Language Server binary end to end and
    /// re-measuring where the client's traffic leaves.
    Deep,
    /// Everything the system can be asked cheaply: the watchdog task, the
    /// installs found. Not the binaries.
    System,
}

impl Ctx {
    fn log(&self, level: Level, msg: impl Into<String>) {
        let _ = self.events.send(Event::Log(level, msg.into()));
        (self.wake)();
    }
    fn busy(&self, what: Option<&str>) {
        let _ = self.events.send(Event::Busy(what.map(|s| s.to_string())));
        (self.wake)();
    }
    /// Shows `what` as the running job until the returned guard is dropped, so
    /// every way out of a command - `continue` and `return` included - clears it.
    fn busy_with(&self, what: &str) -> Busy {
        self.busy(Some(what));
        Busy {
            events: self.events.clone(),
            wake: Rc::clone(&self.wake),
        }
    }
    /// Writes `settings.json`. A failed write never stops the action that
    /// changed the setting, but it is said: otherwise the switch reads as saved
    /// and quietly comes back after a restart.
    fn save_settings(&self) {
        if !self.settings.save() {
            self.log(
                Level::Warn,
                "Не удалось сохранить настройки: изменение действует до перезапуска анлокера.",
            );
        }
    }
}

fn run_worker(
    rx: Receiver<Cmd>,
    events: Sender<Event>,
    wake: Box<dyn Fn() + Send>,
) {
    let mut ctx = Ctx {
        events,
        wake: Rc::from(wake),
        settings: Settings::load(),
        patched_seen: HashMap::new(),
        versions_seen: HashMap::new(),
        unsupported_seen: Default::default(),
        clients_found: None,
        last: None,
    };

    settle_decline(&mut ctx);
    startup_housekeeping(&mut ctx);

    // Inspect installed binaries before reporting their initial patch status.
    push_status(&mut ctx, Scan::Deep);

    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Stop => return,
            Cmd::SetTheme(mode) => {
                if ctx.settings.theme != mode {
                    ctx.settings.theme = mode;
                    ctx.save_settings();
                }
            }
            Cmd::UiReady => {
                // Re-read binary patch status if auto-patch changed an install.
                if auto_patch_found(&mut ctx) {
                    push_status(&mut ctx, Scan::Deep);
                } else {
                    push_status(&mut ctx, Scan::System);
                }
                ctx.busy(None);
            }
            Cmd::Recheck => {
                let _busy = ctx.busy_with("Проверка установок");
                push_status(&mut ctx, Scan::Deep);
            }
            Cmd::DeepRefresh => {
                let _busy = ctx.busy_with("Проверка установок");
                ctx.clients_found = None;
                push_status(&mut ctx, Scan::Deep);
                compare_with_last_check(&mut ctx);
            }
            Cmd::Set(cap, on) => {
                let _busy = ctx.busy_with(cap.title());
                apply(&mut ctx, cap, on);
                ctx.save_settings();
                push_status(&mut ctx, scan_after(cap));
                // Turning auto-patch on is asking for Antigravity to be patched;
                // waiting for the watchdog's next poll would show the switch on
                // and the install still grey.
                if cap == Cap::Watchdog && on && auto_patch_found(&mut ctx) {
                    push_status(&mut ctx, Scan::Deep);
                }
            }
            Cmd::AddPath(p) => {
                if !ctx.settings.manual_paths.contains(&p) {
                    ctx.settings.manual_paths.push(p);
                    ctx.save_settings();
                }
                #[cfg(windows)]
                if is_admin()
                    && ctx.settings.auto_patch_wanted()
                    && background::is_watchdog_enabled()
                {
                    let _ = crate::launch_guard::uninstall();
                }
                let _busy = ctx.busy_with("Проверка установок");
                push_status(&mut ctx, Scan::Deep);
                // The path the user just pointed at is an install found at last.
                if auto_patch_found(&mut ctx) {
                    push_status(&mut ctx, Scan::Deep);
                }
            }
            Cmd::PatchInstall(p) => {
                let _busy = ctx.busy_with("Патч");
                let label = crate::installs::install_label(&p);
                if !patch_found(&mut ctx, vec![(label, p)]) {
                    ctx.log(Level::Warn, format!("{}: патч не записан, см. выше", label));
                }
                push_status(&mut ctx, Scan::Deep);
            }
            Cmd::ForgetPath(p) => {
                ctx.settings.manual_paths.retain(|x| x != &p);
                ctx.save_settings();
                push_status(&mut ctx, Scan::System);
            }
            Cmd::EnableAll => {
                let _busy = ctx.busy_with("Включаю");
                enable_all(&mut ctx);
                ctx.save_settings();
                push_status(&mut ctx, Scan::Deep);
            }
            Cmd::Deactivate => {
                let _busy = ctx.busy_with("Полная деактивация");
                if cfg!(windows) && !is_admin() {
                    ctx.log(Level::Err, "Для полной деактивации запустите анлокер от администратора.");
                    continue;
                }
                ctx.settings.client_patch = false;
                ctx.settings.auto_patch = false;
                ctx.settings.patch_declined = true;
                if !ctx.settings.save() {
                    ctx.log(Level::Err, "Не удалось сохранить отключение автопатча; откат не начат.");
                    continue;
                }
                let errors = crate::deactivate::run(&ctx.settings.manual_paths);
                if errors.is_empty() {
                    let _ = ctx.events.send(Event::Deactivated);
                    (ctx.wake)();
                    return;
                }
                for error in errors {
                    ctx.log(Level::Err, error);
                }
                ctx.log(Level::Warn, "Деактивация не завершена. Устраните ошибки и повторите.");
                push_status(&mut ctx, Scan::Deep);
            }
        }
    }
}

/// Retire the services installed by previous versions before removing the
/// environment that pointed at them. On Windows the old proxy lived inside the
/// DNS relay, which `legacy_dns` takes out.
fn retire_proxy_installation(ctx: &mut Ctx) -> Result<(), String> {
    let had_proxy_env = endpoint::proxy_env_value().is_some();
    let dir = crate::utils::data_dir();
    #[cfg(not(windows))]
    let old_service = background::is_enabled() || background::is_running();
    #[cfg(windows)]
    let old_service = false;
    if !old_service && !had_proxy_env && !ctx.settings.has_retired_proxy_settings
        && !dir.join("upstream.txt").exists() && !dir.join("proxy_port").exists()
    {
        return Ok(());
    }
    #[cfg(not(windows))]
    if old_service {
        background::disable()?;
        if background::is_enabled() || background::is_running() {
            return Err("Не удалось остановить прежнюю службу прокси.".into());
        }
    }
    endpoint::remove_proxy(&legacy_proxy::proxy_url(), &legacy_proxy::ca_cert_path().to_string_lossy())?;
    if had_proxy_env {
        ctx.log(Level::Info, "Перезапустите открытые клиенты Antigravity, чтобы они забыли прежний адрес прокси.");
    }
    for name in ["upstream.txt", "proxy_port"] {
        if let Err(error) = std::fs::remove_file(dir.join(name)) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("Не удалось удалить прежний файл {name}: {error}"));
            }
        }
    }
    if ctx.settings.has_retired_proxy_settings {
        if ctx.settings.auto_patch_wanted() && background::is_watchdog_enabled() {
            #[cfg(windows)]
            {
                if !is_admin() {
                    return Err("Для обновления прежней службы автопатча нужны права администратора.".into());
                }
                background::ensure_installed()?;
            }
            background::enable_watchdog()?;
        }
        if !ctx.settings.save() {
            return Err("Не удалось удалить прежние настройки прокси.".into());
        }
        ctx.settings.has_retired_proxy_settings = false;
    }
    Ok(())
}

/// What runs on its own, before the user has touched anything: the leftovers
/// of older builds come out.
fn startup_housekeeping(ctx: &mut Ctx) {
    retire_dns_bypass(ctx);
    if let Err(error) = retire_proxy_installation(ctx) {
        ctx.log(Level::Warn, error);
    }
    #[cfg(windows)]
    let _ = crate::launch_guard::uninstall();
    #[cfg(windows)]
    if is_admin() {
        match crate::sidecar::reap_orphans() {
            Ok(n) if n > 0 => ctx.log(Level::Info, format!("Закрыто осиротевших процессов Antigravity: {n}")),
            Ok(_) => {}
            Err(e) => ctx.log(Level::Warn, format!("Не удалось убрать фоновые процессы: {e}")),
        }
    }
}

/// Takes out the Windows DNS bypass an older build installed (`legacy_dns`).
///
/// Its rules name a relay this build no longer runs, so left in place they
/// would leave the Google hosts unresolvable. Removing them takes an
/// administrator; without one the journal says what is left and how to remove
/// it. The relay also carried the auto-patch watchdog, so a user who wants
/// auto-patch gets the standalone task in its place.
fn retire_dns_bypass(ctx: &mut Ctx) {
    if !crate::legacy_dns::present() {
        return;
    }
    if !is_admin() {
        ctx.log(
            Level::Warn,
            "На компьютере остался DNS-обход прежней версии анлокера (правила DNS и служба \
             «AG Unlocker DNS»). Запустите анлокер от имени администратора, чтобы убрать его.",
        );
        return;
    }
    match crate::legacy_dns::remove() {
        Ok(()) => ctx.log(
            Level::Ok,
            "DNS-обход прежней версии убран: правила DNS, запись в hosts и служба «AG Unlocker DNS».",
        ),
        Err(e) => ctx.log(
            Level::Warn,
            format!("DNS-обход прежней версии убран не полностью: {e}"),
        ),
    }
    if ctx.settings.auto_patch_wanted() && !background::is_watchdog_enabled() {
        set_watchdog(ctx, true);
    }
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

/// How much of the system has to be re-read after `cap` was flipped.
///
/// The rule is "what could this switch have changed", not "how important is it":
/// System capabilities re-read service and environment state; the client patch
/// additionally requires inspecting the binaries.
fn scan_after(cap: Cap) -> Scan {
    match cap {
        // The one action that changes what is *inside* the binaries, so the one
        // that has to pay for re-reading them.
        Cap::ClientPatch => Scan::Deep,
        Cap::Watchdog => Scan::System,
    }
}

fn push_status(ctx: &mut Ctx, scan: Scan) {
    let status = read_status(ctx, scan == Scan::Deep);

    if scan == Scan::Deep {
        ctx.patched_seen = status
            .installs
            .iter()
            .filter_map(|r| match (&r.path, r.patched) {
                (Some(p), Some(v)) => Some((p.clone(), v)),
                _ => None,
            })
            .collect();
    }
    ctx.last = Some(status.clone());
    let _ = ctx.events.send(Event::Status(Box::new(status)));
    (ctx.wake)();
}

/// The switch note when a macOS `.app` install cannot be patched because macOS
/// App Management refuses the write. Short on purpose — it sits under the
/// «Разблокировка входа» switch at 12 px; the status card carries the full
/// steps.
const APP_MGMT_SWITCH_NOTE: &str =
    "патч не установился: нужно разрешение «Управление приложениями»";

/// The same, for the other direction: the patch was switched off and macOS
/// refuses to take it out, so the switch stays on.
const APP_MGMT_UNPATCH_NOTE: &str =
    "патч не удалось убрать: нужно разрешение «Управление приложениями»";

fn read_status(ctx: &mut Ctx, deep: bool) -> Status {
    let admin = is_admin();

    // The installs and the watchdog task are independent of one another and
    // both spawn helpers; run at once the refresh costs the slower one. They
    // only read, so there is nothing here for them to race over.
    let settings = &ctx.settings;
    let patched_seen = &ctx.patched_seen;
    let versions_seen = &ctx.versions_seen;
    let unsupported_seen = &ctx.unsupported_seen;
    let ((installs, found), watchdog) =
        std::thread::scope(|scope| {
            let installs = scope.spawn(move || {
                let seen = Seen {
                    patched: patched_seen,
                    versions: versions_seen,
                    unsupported: unsupported_seen,
                };
                collect_installs(settings, deep, &seen)
            });
            let watchdog = scope.spawn(move || read_watchdog(admin));
            (
                installs.join().unwrap_or_default(),
                watchdog.join().unwrap_or(State::Off),
            )
        });
    if deep {
        ctx.unsupported_seen = installs
            .iter()
            .filter(|r| r.unsupported)
            .filter_map(|r| r.path.clone())
            .collect();
        ctx.versions_seen = found
            .iter()
            .map(|f| (f.path.clone(), f.version.clone()))
            .collect();
        ctx.clients_found = Some(found);
    }

    // macOS: an install left unpatched because its `.app` bundle is
    // App-Management protected is the one case where "пропатчены не все
    // установки" is a dead end — the button that patches it fails the same way.
    // Detect it so the card and the switch can say what macOS actually wants,
    // probing only the installs that are still unpatched.
    //
    // The other direction too: with the patch switched off, a still-patched
    // install whose write is refused is why the switch snaps back to on after
    // every click (field report, 2026-11-25). Probed only then - while the
    // patch is wanted, a patched install needs no write.
    #[cfg(target_os = "macos")]
    let blocked_where = |want: bool| {
        installs.iter().any(|r| {
            r.patched == Some(want)
                && r.path.as_deref().is_some_and(|p| {
                    crate::patch_binary::binary_targets(p)
                        .iter()
                        .any(|t| crate::macos::write_blocked_by_app_management(t))
                })
        })
    };
    #[cfg(target_os = "macos")]
    let patch_blocked = blocked_where(false);
    #[cfg(target_os = "macos")]
    let unpatch_blocked = !ctx.settings.client_patch && blocked_where(true);
    #[cfg(not(target_os = "macos"))]
    let (patch_blocked, unpatch_blocked) = (false, false);

    let patched: Vec<bool> = installs.iter().filter_map(|i| i.patched).collect();
    let client_patch = if patched.is_empty() {
        // Not inspected yet, or nothing found. Fall back to what the user asked
        // for rather than claiming knowledge we do not have.
        if ctx.settings.client_patch {
            State::Partial("состояние ещё не проверено".into())
        } else {
            State::Off
        }
    } else if unpatch_blocked {
        // Still patched though switched off: on, with the reason it stays so.
        State::Partial(APP_MGMT_UNPATCH_NOTE.into())
    } else if patched.iter().all(|p| *p) {
        State::On
    } else if patched.iter().any(|p| *p) {
        // Some patched, some not: still "on-ish", so the switch stays on, but the
        // note names the real blocker when there is one.
        State::Partial(if patch_blocked { APP_MGMT_SWITCH_NOTE } else { "пропатчены не все установки" }.into())
    } else if patch_blocked {
        // None patched and the write is refused: off, but with the reason, so the
        // switch is not a silent dead end.
        State::OffNote(APP_MGMT_SWITCH_NOTE.into())
    } else {
        State::Off
    };

    Status {
        admin,
        client_patch,
        watchdog,
        installs,
        patch_blocked,
        unpatch_blocked,
    }
}

/// Windows registers the watcher as a machine task, which takes UAC; on Linux
/// it is a user unit and anyone may have it. Without this the «Включить всё»
/// path and the patch switch skipped auto-patch for every non-root user, and the
/// row stayed off for good.
fn watchdog_allowed(admin: bool) -> bool {
    admin || !cfg!(target_os = "windows")
}

fn read_watchdog(admin: bool) -> State {
    if background::is_watchdog_enabled() {
        State::On
    } else if !admin && cfg!(target_os = "windows") {
        State::Blocked("нужны права администратора".into())
    } else {
        State::Off
    }
}

/// The kinds, in the order the window lists them. VS Code is the Antigravity
/// extension's backend in `~/.gemini/bin` (`install_label`).
const INSTALL_KINDS: [&str; 4] = [
    "Antigravity 2.0",
    "Antigravity IDE",
    "Antigravity CLI",
    "Antigravity для VS Code",
];

/// What the last deep pass learned, for a cheap pass to show without reading
/// the binaries again.
struct Seen<'a> {
    patched: &'a HashMap<PathBuf, bool>,
    versions: &'a HashMap<PathBuf, ClientVersion>,
    unsupported: &'a std::collections::HashSet<PathBuf>,
}

/// The rows of the paths list, and - on a deep pass - every install found with
/// its client version, for «Проверить» to compare (`client_check`).
fn collect_installs(
    settings: &Settings,
    deep: bool,
    seen: &Seen,
) -> (Vec<InstallRow>, Vec<crate::client_check::Found>) {
    // A path the user pointed at wins over one the scan found: pointing at it is
    // what they do when the scan picked the wrong copy.
    let mut chosen: Vec<(PathBuf, bool)> = settings
        .manual_paths
        .iter()
        .map(|p| (p.clone(), true))
        .collect();
    for path in crate::installs::discover_installs_fast() {
        if !chosen.iter().any(|(p, _)| p == &path) {
            chosen.push((path, false));
        }
    }

    let mut rows: Vec<InstallRow> = Vec::new();
    for label in INSTALL_KINDS {
        let hit = chosen
            .iter()
            .find(|(p, _)| crate::installs::install_label(p) == label)
            .cloned();
        rows.push(match hit {
            Some((path, manual)) => InstallRow {
                label,
                patched: None,
                manual,
                path: Some(path),
                version: None,
                unsupported: false,
            },
            None => InstallRow {
                label,
                patched: None,
                manual: false,
                path: None,
                version: None,
                unsupported: false,
            },
        });
    }
    // Anything the user pointed at that does not answer to one of the three
    // names still gets a row - it is theirs, and dropping it silently would look
    // like the pencil did nothing.
    for (path, manual) in &chosen {
        if !manual || rows.iter().any(|r| r.path.as_ref() == Some(path)) {
            continue;
        }
        rows.push(InstallRow {
            label: crate::installs::install_label(path),
            patched: None,
            manual: true,
            path: Some(path.clone()),
            version: None,
            unsupported: false,
        });
    }

    // Every copy, not only the one per kind the rows show: two IDEs are two
    // installs to compare. Cheap file reads, plus `agy --version` for the CLI.
    // A path the user added by hand stays in the settings after the install
    // is deleted, and the label of a folder that is not there is a guess: it is
    // no install found, whatever its row still shows.
    let found: Vec<crate::client_check::Found> = if deep {
        chosen
            .iter()
            .filter(|(path, _)| path.is_dir())
            .map(|(path, _)| {
                let kind = crate::installs::install_label(path);
                crate::client_check::Found {
                    kind,
                    path: path.clone(),
                    version: crate::client_check::read(path, kind),
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    for row in &mut rows {
        let Some(path) = row.path.clone() else {
            continue;
        };
        if deep {
            let state = patch_binary::inspect_install(&path);
            row.patched = if state.is_empty() {
                None
            } else {
                Some(state.fully_patched())
            };
            row.unsupported = is_unsupported(&state);
        } else {
            row.patched = seen.patched.get(&path).copied();
            row.unsupported = seen.unsupported.contains(&path);
        }
        row.version = if deep {
            found.iter().find(|f| f.path == path).map(|f| f.version.clone())
        } else {
            seen.versions.get(&path).cloned()
        };
    }
    (rows, found)
}

/// Not fully patched, and at least one binary has neither the original nor the
/// patched name: this unlocker does not know that build of Antigravity.
fn is_unsupported(state: &patch_binary::InstallState) -> bool {
    !state.fully_patched()
        && state
            .files
            .iter()
            .any(|(_, s)| *s == patch_binary::FileState::SignatureMissing)
}

/// «Что изменилось с прошлой проверки?»: compares what the deep pass of
/// «Проверить» just found with the snapshot of the previous check, saves the
/// new one and hands the summary to the window.
///
/// Only after a pass that finished: `clients_found` is cleared before it and
/// set at its end, so a check that never got there leaves the old snapshot
/// untouched.
fn compare_with_last_check(ctx: &mut Ctx) {
    let Some(found) = ctx.clients_found.take() else {
        return;
    };
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let previous = crate::client_check::load();
    let (mut summary, snapshot) = crate::client_check::compare(
        previous.as_ref(),
        &found,
        now_unix,
        &crate::client_check::local_label(),
    );
    if !crate::client_check::save(&snapshot) {
        summary.save_failed = true;
        ctx.log(
            Level::Warn,
            "Не удалось сохранить результат проверки: следующая проверка сравнит с предыдущим снимком.",
        );
    }
    let _ = ctx.events.send(Event::Checked(Box::new(summary)));
    (ctx.wake)();
}

// ---------------------------------------------------------------------------
// Applying a switch
// ---------------------------------------------------------------------------

fn apply(ctx: &mut Ctx, cap: Cap, on: bool) {
    if cap.needs_admin() && !is_admin() {
        ctx.log(
            Level::Err,
            "Для операции нужны права администратора.",
        );
        return;
    }

    match (cap, on) {
        (Cap::ClientPatch, true) => {
            // From the click, unlike the line below: the user wants the patch
            // whether or not an install was found to take it, and auto-patch
            // puts it on whatever turns up later (D27).
            ctx.settings.patch_declined = false;
            // Set from the result, not from the click: a run that found no
            // install patched nothing, and persisting `true` there would leave
            // the switch reading On for ever on a machine with no Antigravity.
            ctx.settings.client_patch = enable_client_patch(ctx);
            // Switching the patch off took the watchdog task down with it, so
            // it comes back with the patch while auto-patch is wanted.
            if watchdog_allowed(is_admin())
                && ctx.settings.auto_patch_wanted()
                && !background::is_watchdog_enabled()
            {
                set_watchdog(ctx, true);
            }
        }
        (Cap::ClientPatch, false) => {
            ctx.settings.client_patch = false;
            // The one wish auto-patch has to respect (G38). Saved before
            // anything is unpatched, so a watchdog reading the file mid-run
            // already sees it.
            ctx.settings.patch_declined = true;
            if !ctx.settings.save() {
                ctx.log(
                    Level::Warn,
                    "Настройки не сохранились (файл занят?) — автопатч может вернуть патч. Выключите и «Автопатч».",
                );
            }
            disable_client_patch(ctx);
        }
        (Cap::Watchdog, on) => {
            ctx.settings.auto_patch = on;
            // Auto-patch switched on is the newer wish, and it means "keep
            // Antigravity patched" - a patch declined earlier would otherwise
            // leave the switch on and the watchdog doing nothing.
            if on {
                ctx.settings.patch_declined = false;
            }
            set_watchdog(ctx, on);
        }
    }
}

// --- the two buttons --------------------------------------------------------

/// «Включить всё». Each part only if it is not on already: the patch first (it
/// closes Antigravity, so nothing is holding a file), then auto-patch.
fn enable_all(ctx: &mut Ctx) {
    let admin = is_admin() || !cfg!(target_os = "windows");
    // "Everything" includes the patch on installs that do not exist yet.
    ctx.settings.patch_declined = false;
    // Only when it is not already on everywhere: patching closes Antigravity,
    // and closing it for a no-op is exactly the kind of surprise this button
    // must not have.
    if !patch_is_on(ctx) {
        apply(ctx, Cap::ClientPatch, true);
    }
    // Whether or not the patch found anything to patch: auto-patch is what
    // patches the Antigravity installed after this click (D27).
    if watchdog_allowed(admin) && !background::is_watchdog_enabled() {
        apply(ctx, Cap::Watchdog, true);
    }
    ctx.log(
        Level::Ok,
        "Готово. Откройте Antigravity и напишите что-нибудь в чат — здесь появится подтверждение, что модель ответила.",
    );
}

fn patch_is_on(ctx: &Ctx) -> bool {
    ctx.last
        .as_ref()
        .is_some_and(|s| s.client_patch == State::On)
}

// --- client patch ----------------------------------------------------------

/// Settles `patch_declined` for a settings file an older build wrote (D27).
///
/// Before D27 a patch switched off by hand left two traces: `client_patch`
/// false, and the standalone watchdog task removed (`disable_client_patch`).
/// `parse` could only read the first and so took every patch-off file as
/// declined. The task is the second trace, and only this side can ask for it:
/// with it still registered the user saw auto-patch *on*, and it may act -
/// which is the owner's own machine (G55). Written back at once, so the watchdog
/// reads the settled answer and this runs once per machine.
fn settle_decline(ctx: &mut Ctx) {
    if !ctx.settings.decline_unrecorded {
        return;
    }
    ctx.settings.patch_declined = !ctx.settings.client_patch && !background::is_watchdog_enabled();
    ctx.settings.decline_unrecorded = false;
    ctx.save_settings();
}

/// Auto-patch from the window (D27): every install the last deep scan found
/// unpatched is patched now, without a click, while auto-patch is on and the
/// patch was not switched off by hand. True when something was written, so the
/// caller knows the dots need a deep re-read.
///
/// The watchdog's own primitive, not `enable_client_patch`: that one closes
/// every Antigravity process up front, which is right for a button the user
/// pressed and wrong for something nobody asked for this second. This one
/// closes a process only when a binary it holds cannot be written otherwise -
/// and Desktop restarts its language server by itself and reloads the window,
/// which is what brings a black window back to life.
fn auto_patch_found(ctx: &mut Ctx) -> bool {
    // Only while the switch is drawn on («при включенной опции»). Its state is
    // the watchdog task, which a user without admin rights cannot have on
    // Windows; patching behind a switch that reads off is the surprise the
    // switch exists to rule out.
    let switch_on = ctx.last.as_ref().is_some_and(|s| s.watchdog.is_on());
    if !switch_on || !ctx.settings.auto_patch_wanted() {
        return false;
    }
    let found: Vec<(&'static str, PathBuf)> = ctx
        .last
        .as_ref()
        .map(|s| {
            s.installs
                .iter()
                .filter(|r| r.patched == Some(false))
                .filter_map(|r| Some((r.label, r.path.clone()?)))
                .collect()
        })
        .unwrap_or_default();
    patch_found(ctx, found)
}

/// Patches the given installs without closing anything. The shared body of
/// auto-patch and of the row's «Пропатчить» button, which is what a user is left
/// with when the automatic pass could not write.
fn patch_found(ctx: &mut Ctx, found: Vec<(&'static str, PathBuf)>) -> bool {
    if found.is_empty() {
        return false;
    }

    ctx.busy(Some("Автопатч"));
    let mut wrote = false;
    for (label, inst) in found {
        // Never a password prompt nobody asked for: the automatic pass leaves a
        // root-owned install to the button, which asks.
        if crate::elevate::needs_root(&inst) {
            ctx.log(
                Level::Warn,
                format!(
                    "Автопатч: {} — установка принадлежит root. Нажмите «Включить всё» и введите пароль.",
                    label
                ),
            );
            continue;
        }
        let mut patched = 0usize;
        let mut unknown = 0usize;
        let mut failed: Option<String> = None;
        for (target, outcome) in crate::watchdog::patch_now(&inst) {
            match outcome {
                patch_binary::RepatchOutcome::Repatched(_) => {
                    patched += 1;
                    // The IDE's main.js has a pattern of its own.
                    if target.extension().and_then(|e| e.to_str()) != Some("js") {
                        if let Some(w) = patch_binary::gate_field_warning(&target) {
                            ctx.log(Level::Warn, w);
                        }
                    }
                }
                patch_binary::RepatchOutcome::AlreadyPatched => {}
                patch_binary::RepatchOutcome::SignatureMissing => unknown += 1,
                patch_binary::RepatchOutcome::Failed(e)
                | patch_binary::RepatchOutcome::Deferred(e) => failed = Some(e),
            }
        }
        let where_ = crate::utils::mask_path(&inst.display().to_string());
        if patched > 0 {
            wrote = true;
            ctx.log(
                Level::Ok,
                format!("Автопатч: {} — патч наложен ({})", label, where_),
            );
        }
        if let Some(e) = failed {
            // Closing Antigravity does not help against App Management; the
            // error already says what does.
            #[cfg(target_os = "macos")]
            if crate::macos::is_app_management_refusal(&e) {
                ctx.log(Level::Err, format!("{label} — патч не записан: {e}"));
                continue;
            }
            ctx.log(
                Level::Warn,
                format!(
                    "Автопатч: {} — не удалось записать ({}). Закройте Antigravity и нажмите «Включить всё».",
                    label, e
                ),
            );
        } else if unknown > 0 && patched == 0 {
            // The watchdog's rule (I19): a build this patcher does not know is
            // left exactly as it is, so Antigravity shows its own error.
            ctx.log(
                Level::Warn,
                format!(
                    "Автопатч: {} — эта сборка Antigravity анлокеру ещё не знакома, файлы не тронуты. Нужна новая версия анлокера. [{}]",
                    label,
                    patch_binary::describe_targets(&inst)
                ),
            );
        }
    }
    if wrote {
        // What the switch falls back to before the next deep read, and what an
        // older build reading this file takes as the user's wish. A manual
        // «Пропатчить» on a row is also a fresh wish for the patch: keeping
        // `patch_declined` set from an earlier off click would leave the
        // watchdog off even when `auto_patch` is on.
        ctx.settings.client_patch = true;
        ctx.settings.patch_declined = false;
        ctx.save_settings();
    }
    // Left raised: every caller re-reads the installs next and lowers it after.
    wrote
}

fn enable_client_patch(ctx: &mut Ctx) -> bool {
    ctx.log(Level::Step, "Патч клиента Antigravity");
    patch_binary::kill_affected_processes();

    let installs = crate::installs::find_all_installs();
    let manual: Vec<PathBuf> = ctx.settings.manual_paths.clone();
    let mut targets = installs;
    for p in manual {
        if !targets.contains(&p) {
            targets.push(p);
        }
    }

    if targets.is_empty() {
        ctx.log(
            Level::Err,
            "Установки Antigravity не найдены. Укажите путь вручную (карандаш).",
        );
        return false;
    }

    let mut ok = 0usize;
    for inst in &targets {
        // A root-owned Linux install: only this write is done as root, behind
        // the desktop's password prompt (`elevate`).
        if crate::elevate::needs_root(inst) {
            let where_ = crate::utils::mask_path(&inst.display().to_string());
            ctx.log(
                Level::Step,
                format!("{where_} принадлежит root — запрашиваю пароль для записи патча"),
            );
            match crate::elevate::patch_as_root(inst) {
                Ok(done) => {
                    ok += 1;
                    ctx.log(Level::Ok, format!("{} — {}", done.label, where_));
                    for w in done.warnings {
                        ctx.log(Level::Warn, w);
                    }
                }
                Err(e) => ctx.log(Level::Err, format!("{where_} — {e}")),
            }
            continue;
        }
        match crate::patch_install::process_install(inst) {
            Ok(outcome) => {
                ok += 1;
                ctx.log(
                    Level::Ok,
                    format!(
                        "{} — {}",
                        outcome.label,
                        crate::utils::mask_path(&inst.display().to_string())
                    ),
                );
                for w in outcome.warnings {
                    ctx.log(Level::Warn, w);
                }
            }
            Err(e) => ctx.log(
                Level::Err,
                format!(
                    "{} — {}",
                    crate::utils::mask_path(&inst.display().to_string()),
                    e
                ),
            ),
        }
    }

    if ok == 0 {
        ctx.log(Level::Err, "Ни одна установка не пропатчена.");
        return false;
    }

    // I39: the legacy CA comes out last.
    legacy_proxy::remove_legacy_ca_quiet();

    ctx.log(Level::Ok, format!("Пропатчено установок: {}", ok));
    true
}

fn disable_client_patch(ctx: &mut Ctx) {
    ctx.log(Level::Step, "Снятие патча клиента");

    // I20: a live watchdog treats an unpatch as an update and puts the patch
    // straight back, so it stops first. It is NOT restored afterwards: a
    // watchdog is a process whose whole job is to put the patch back, and
    // restoring it here undid the unpatch about four seconds later and flipped
    // the switch on again. `settings.auto_patch` keeps its value, so the
    // watchdog returns the moment the patch does.
    background::disable_watchdog();
    // The service copy an older build's HTTP proxy left (macOS, Linux).
    #[cfg(not(windows))]
    let _ = background::disable();

    patch_binary::kill_affected_processes();

    let mut targets = crate::installs::find_all_installs();
    for p in ctx.settings.manual_paths.clone() {
        if !targets.contains(&p) {
            targets.push(p);
        }
    }

    // I45: every step runs, each judged on its own. No `?` between them.
    for inst in &targets {
        let where_ = crate::utils::mask_path(&inst.display().to_string());
        // Each file is judged on its own (I45), and a failure is said out loud:
        // a count alone turned "one of two files could not be written" into a
        // clean revert, and the user kept a half-patched install. A root-owned
        // install (`/opt`) is reverted through pkexec, as it was patched: written
        // from here it only ever failed with `Permission denied`.
        // Asked only when there is something to take off: a clean root-owned
        // install does not deserve a password prompt.
        let patched_here = patch_binary::inspect_install(inst)
            .files
            .iter()
            .any(|(_, st)| {
                matches!(
                    st,
                    patch_binary::FileState::Patched | patch_binary::FileState::Partial
                )
            });
        let done = if patched_here && crate::elevate::needs_root(inst) {
            ctx.log(
                Level::Info,
                format!("{} — установка принадлежит root, запрашиваю пароль", where_),
            );
            match crate::elevate::unpatch_as_root(inst) {
                Ok(d) => d,
                Err(e) => {
                    ctx.log(Level::Err, format!("{} — {}", where_, e));
                    continue;
                }
            }
        } else {
            crate::elevate::revert_files(inst)
        };
        for e in &done.errors {
            ctx.log(Level::Err, format!("{} — {}", where_, e));
        }
        for w in &done.warnings {
            ctx.log(Level::Warn, format!("{} — {}", where_, w));
        }
        let reverted = done.files;
        if let Err(e) = endpoint::remove_ide(inst) {
            ctx.log(Level::Warn, format!("Оверрайд эндпоинта не снят: {}", e));
        }
        ctx.log(
            Level::Ok,
            format!("{} — возвращено файлов: {}", where_, reverted),
        );
    }
    if let Err(e) = endpoint::remove_cli() {
        ctx.log(Level::Warn, format!("Переменная CLI не снята: {}", e));
    }

    // The proxy variable is only read by a patched binary, so an unpatched
    // machine must not keep it: it would sit in the user environment forever,
    // naming a port nothing listens on.
    clear_legacy_proxy(ctx);
}

// --- watchdog --------------------------------------------------------------

fn set_watchdog(ctx: &mut Ctx, on: bool) {
    if !on {
        background::disable_watchdog();
        ctx.log(Level::Ok, "Автовосстановление патча отключено.");
        return;
    }
    // The task launches the copy in %ProgramData% (or the service copy on
    // macOS and Linux), so it has to be there first.
    if let Err(e) = background::ensure_installed() {
        ctx.log(
            Level::Warn,
            format!("Не удалось установить копию для автопатча: {}", e),
        );
    }
    match background::enable_watchdog() {
        Ok(()) => ctx.log(Level::Ok, "Автовосстановление патча включено."),
        Err(e) => ctx.log(Level::Err, format!("Не удалось включить: {}", e)),
    }
}

fn clear_legacy_proxy(ctx: &mut Ctx) {
    let url = legacy_proxy::proxy_url();
    // I45 again: `remove_proxy` collects its own failures and joins them, so a
    // half-failed removal still takes off everything it can.
    match endpoint::remove_proxy(&url, "") {
        Ok(()) => ctx.log(Level::Ok, "Локальный прокси отключён."),
        Err(e) => ctx.log(Level::Warn, format!("Снято не полностью: {}", e)),
    }
}

/// Whether a path looks like an install root, for the manual "pencil" dialog.
pub fn resolve_manual_path(raw: &Path) -> Option<PathBuf> {
    crate::installs::resolve_install_root(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capability_that_edits_system_policy_asks_for_admin_on_windows() {
        // The trap this guards: without elevation the task cmdlets do not fail,
        // they silently do nothing — so an unelevated switch would render as
        // changed while the task stayed as it was.
        assert_eq!(Cap::Watchdog.needs_admin(), cfg!(target_os = "windows"));
        assert!(!Cap::ClientPatch.needs_admin(), "the patch needs no UAC");
    }

    #[test]
    fn a_partial_state_still_reads_as_on() {
        // Half-patched must not draw as off: the user would flip it on and get
        // a no-op on the installs that are already done.
        assert!(State::Partial("x".into()).is_on());
        assert!(!State::Blocked("нет прав".into()).is_on());
        assert!(!State::Off.is_on());
    }

    /// Only the patch changes what is inside the binaries, so only it pays for
    /// reading them again.
    #[test]
    fn only_the_patch_pays_for_a_deep_scan() {
        assert_eq!(scan_after(Cap::Watchdog), Scan::System);
        assert_eq!(scan_after(Cap::ClientPatch), Scan::Deep);
    }

    fn blank_status() -> Status {
        Status {
            admin: true,
            installs: Vec::new(),
            client_patch: State::Off,
            watchdog: State::Off,
            patch_blocked: false,
            unpatch_blocked: false,
        }
    }

    /// The note under the patch switch says which way macOS refused, and
    /// nothing at all when it did not.
    #[test]
    fn the_app_management_note_names_the_direction() {
        let mut s = blank_status();
        assert_eq!(s.app_management_note(), None);
        s.patch_blocked = true;
        let patch = s.app_management_note().unwrap();
        assert!(patch.title.contains("не установился"));
        assert!(patch.detail.contains("Управление приложениями"));
        assert!(patch.detail.contains("Выключите и включите снова"));
        s.unpatch_blocked = true;
        assert!(s.app_management_note().unwrap().title.contains("не удалось убрать"));
    }

    #[test]
    fn a_build_with_no_known_signature_is_unsupported_not_unpatched() {
        use patch_binary::{FileState, InstallState};
        let state = |files: Vec<FileState>| InstallState {
            files: files.into_iter().map(|s| (PathBuf::from("x"), s)).collect(),
        };
        assert!(is_unsupported(&state(vec![FileState::SignatureMissing])));
        assert!(is_unsupported(&state(vec![FileState::Patched, FileState::SignatureMissing])));
        assert!(!is_unsupported(&state(vec![FileState::Unpatched])));
        assert!(!is_unsupported(&state(vec![FileState::Patched])));
        assert!(!is_unsupported(&state(vec![])));
    }

    /// «Проверить» end to end, through the worker exactly as the window drives
    /// it: the real Desktop/CLI of this machine plus a stand-in IDE added by
    /// hand, with the data folder (settings, snapshot) in a temp dir.
    ///
    ///     cargo test the_check_button_end_to_end -- --ignored --nocapture
    #[test]
    #[ignore = "scans this machine's real installs and sets XDG_DATA_HOME; run alone"]
    fn the_check_button_end_to_end() {
        use crate::client_check::{FIRST_CHECK, NO_CHANGES};
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!("ag_check_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("data");
        let ide = root.join("Antigravity IDE");
        std::fs::create_dir_all(ide.join("resources/app/out")).unwrap();
        let set_ide = |text: &str| std::fs::write(ide.join("resources/app/package.json"), text).unwrap();
        set_ide(r#"{"version":"2.35.1"}"#);
        std::env::set_var("XDG_DATA_HOME", &data);
        let settings = Settings {
            auto_patch: false,
            patch_declined: true,
            manual_paths: vec![ide.clone()],
            ..Settings::default()
        };
        assert!(settings.save());
        let snapshot = data.join("agunlocker/client_snapshot.json");

        // One window: a worker, its startup scan, then the button.
        struct Window {
            worker: Worker,
            events: Receiver<Event>,
        }
        let open = || {
            let (tx, events) = mpsc::channel();
            let worker = spawn(tx, Box::new(|| {}));
            Window { worker, events }
        };
        let press = |w: &Window| -> (CheckSummary, Status) {
            w.worker.send(Cmd::DeepRefresh);
            let mut status = None;
            loop {
                match w.events.recv_timeout(Duration::from_secs(120)).expect("worker answers") {
                    Event::Status(s) => status = Some(*s),
                    Event::Checked(c) => {
                        let summary = *c;
                        for l in &summary.lines {
                            println!("  [{:?}] {}", l.tone, l.text);
                        }
                        if let Some(at) = &summary.previous_check {
                            println!("  Время предыдущей проверки: {at}");
                        }
                        return (summary, status.expect("a status before the summary"));
                    }
                    _ => {}
                }
            }
        };
        let texts = |s: &CheckSummary| s.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
        let ide_row = |st: &Status| {
            st.installs
                .iter()
                .find(|r| r.path.as_ref() == Some(&ide))
                .expect("IDE row")
                .version
                .clone()
        };

        println!("1. Первая проверка");
        let w = open();
        // The startup scan is not a check: it writes no snapshot.
        std::thread::sleep(Duration::from_secs(3));
        assert!(!snapshot.exists(), "only «Проверить» writes the snapshot");
        let (s, st) = press(&w);
        assert_eq!(texts(&s), [FIRST_CHECK]);
        assert_eq!(ide_row(&st), Some(ClientVersion::Known("2.35.1".into())));
        let saved = std::fs::read_to_string(&snapshot).unwrap();
        println!("{saved}");
        assert!(saved.contains("2.35.1"));

        println!("2. Повторная проверка без изменений");
        let (s, _) = press(&w);
        assert_eq!(texts(&s), [NO_CHANGES]);
        assert!(s.previous_check.is_some());
        w.worker.send(Cmd::Stop);

        println!("3. Перезапуск, затем обновилась только IDE");
        set_ide(r#"{"version":"2.35.2"}"#);
        let w = open();
        std::thread::sleep(Duration::from_secs(3));
        let before_press = std::fs::read_to_string(&snapshot).unwrap();
        let (s, _) = press(&w);
        assert_ne!(before_press, std::fs::read_to_string(&snapshot).unwrap());
        assert_eq!(texts(&s), ["Обновилась только IDE · 2.35.1 → 2.35.2"]);

        println!("4. Ошибка чтения версии IDE");
        set_ide("{ broken");
        let (s, st) = press(&w);
        assert_eq!(
            texts(&s),
            [NO_CHANGES, "Версию IDE прочитать не удалось · для сравнения сохранена 2.35.2"]
        );
        assert_eq!(ide_row(&st), Some(ClientVersion::Unreadable));
        assert!(std::fs::read_to_string(&snapshot).unwrap().contains("2.35.2"));

        println!("5. Понижение версии IDE");
        set_ide(r#"{"version":"2.35.1"}"#);
        let (s, _) = press(&w);
        assert_eq!(texts(&s), ["Версия IDE изменилась · 2.35.2 → 2.35.1"]);

        println!("6. IDE удалена");
        std::fs::remove_dir_all(&ide).unwrap();
        let (s, _) = press(&w);
        assert_eq!(texts(&s), ["IDE больше не обнаружена"]);
        w.worker.send(Cmd::Stop);

        std::fs::remove_dir_all(&root).ok();
    }
}

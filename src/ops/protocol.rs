//! Messages and status snapshots shared by the interfaces and the worker.

use std::path::PathBuf;

pub use crate::client_check::{ClientVersion, Summary as CheckSummary};

/// Everything the UI can flip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cap {
    /// Switch 1: the client patch that lifts the account-region block.
    ClientPatch,
    /// Re-applies the patch after Antigravity updates itself.
    Watchdog,
}

impl Cap {
    /// Windows registers the watchdog as a machine task, which takes UAC.
    /// Without admin the cmdlets do not fail — they carry `-ErrorAction
    /// SilentlyContinue` — they quietly do nothing, which is exactly the way a
    /// switch ends up lying.
    pub fn needs_admin(self) -> bool {
        cfg!(target_os = "windows") && matches!(self, Cap::Watchdog)
    }

    pub fn title(self) -> &'static str {
        match self {
            Cap::ClientPatch => "Разблокировать вход в аккаунт",
            Cap::Watchdog => "Автопатч Antigravity",
        }
    }
}

/// Where a capability actually is, as opposed to where the user put the switch.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    On,
    Off,
    /// On, but not the whole way — some installs patched and some not.
    Partial(String),
    /// **Off**, with a line saying what being off costs. Draws as an off switch.
    ///
    /// Not a flavour of `Partial`, and the difference is a bug that shipped:
    /// `is_on()` is true for `Partial`, so a switch whose off state was described
    /// with one drew itself back **on** the moment the worker's snapshot landed —
    /// such a switch could not be turned off at all, while the log said it had
    /// been. A note is a note; whether the thing is on is a
    /// separate question and now has a separate variant.
    OffNote(String),
    /// Cannot be turned on right now, for example without administrator rights.
    /// Drawn as an off switch with the reason next to it.
    Blocked(String),
}

impl State {
    pub fn is_on(&self) -> bool {
        matches!(self, State::On | State::Partial(_))
    }
    pub fn note(&self) -> Option<&str> {
        match self {
            State::Partial(s) | State::Blocked(s) | State::OffNote(s) => Some(s),
            _ => None,
        }
    }
}

/// One Antigravity *kind*, as the paths list draws it.
///
/// There is a row per kind rather than per found install, and it survives the
/// kind not being installed: an empty row with a pencil is how a user says
/// "it is here, you missed it". A list that only shows what was found gives
/// them nowhere to say it.
#[derive(Debug, Clone)]
pub struct InstallRow {
    /// `None` when this kind was neither found nor pointed at by hand.
    pub path: Option<PathBuf>,
    pub label: &'static str,
    /// `None` while it has not been inspected yet — inspecting reads the whole
    /// Language Server binary, so it is not done on the drawing thread.
    pub patched: Option<bool>,
    /// Added by hand through the pencil, rather than found by the scan.
    pub manual: bool,
    /// The client's own version (Antigravity's, not the fork's). `None` until a
    /// full check has read it.
    pub version: Option<ClientVersion>,
    /// Not patched, and a binary of it has no place the patch knows: a build of
    /// Antigravity newer than this unlocker. Said as such rather than as «патч
    /// не подтверждён», which reads as something the user should retry.
    pub unsupported: bool,
}

/// A whole-system snapshot. Produced on the worker, rendered on the UI thread.
#[derive(Debug, Clone)]
pub struct Status {
    pub admin: bool,
    pub installs: Vec<InstallRow>,
    pub client_patch: State,
    pub watchdog: State,
    /// macOS only: an install was found unpatched and its binary cannot be
    /// written because the `.app` bundle is App-Management protected. The card
    /// says what to do about it instead of the bare "пропатчены не все
    /// установки"; always false off macOS.
    pub patch_blocked: bool,
    /// macOS only: the patch was switched off (or deactivated), an install is
    /// still patched, and its `.app` bundle refuses the write - the unpatch
    /// cannot land, so the switch keeps reading on. Always false off macOS.
    pub unpatch_blocked: bool,
}

/// An App Management refusal in words: what went wrong, and what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppManagementNote {
    pub title: String,
    pub detail: String,
}

impl Status {
    /// What to do about an App Management refusal, for above the patch switch
    /// and in the overview; `None` when nothing is refused. Names what to
    /// switch on for this very process (`macos::app_management_grantee`).
    pub fn app_management_note(&self) -> Option<AppManagementNote> {
        if !self.patch_blocked && !self.unpatch_blocked {
            return None;
        }
        #[cfg(target_os = "macos")]
        let who = crate::macos::app_management_grantee();
        #[cfg(not(target_os = "macos"))]
        let who = String::from("программу, из которой запущен анлокер");
        let (title, what, then) = if self.unpatch_blocked {
            (
                "Патч не удалось убрать: нужно разрешение macOS",
                "вернуть исходные файлы Antigravity, поэтому патч остался",
                "ещё раз выключите «Разблокировку входа»",
            )
        } else {
            (
                "Патч не установился: нужно разрешение macOS",
                "изменить файлы Antigravity",
                "нажмите «Пропатчить» на вкладке «Установки»",
            )
        };
        // The last line: the releases are signed ad hoc, so an update of the
        // unlocker is a different program to macOS. The switch can read on from
        // the previous build while the write is still refused.
        Some(AppManagementNote {
            title: title.into(),
            detail: format!(
                "Анлокер не смог {what}.\n\
                 1. Откройте «Управление приложениями» кнопкой ниже и включите {who}.\n\
                 2. Вернитесь сюда и {then}.\n\
                 Уже включено? Выключите и включите снова: после обновления анлокера \
                 разрешение может сброситься."
            ),
        })
    }

    pub fn get(&self, cap: Cap) -> &State {
        match cap {
            Cap::ClientPatch => &self.client_patch,
            Cap::Watchdog => &self.watchdog,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Step,
    Info,
    Ok,
    Warn,
    Err,
}

/// Worker → UI.
pub enum Event {
    Log(Level, String),
    Status(Box<Status>),
    /// `Some(what)` while an action runs, `None` when the queue drains. The UI
    /// dims the switches in between so a second click cannot queue a race.
    Busy(Option<String>),
    /// What «Проверить» found changed since the check before it.
    Checked(Box<CheckSummary>),
    Deactivated,
}

/// UI → worker.
pub enum Cmd {
    /// The UI is up. Auto-patch may now act on the initial scan. Sent once at
    /// startup.
    UiReady,
    /// Persist the user's UI theme preference.
    SetTheme(crate::settings::ThemeMode),
    /// Re-read the system *including* whether each install is patched, which
    /// means reading every Language Server binary end to end.
    DeepRefresh,
    /// The same re-read without the «Что изменилось» comparison: what the
    /// window asks for by itself when the user comes back from System Settings,
    /// to see whether macOS now lets the patch be written.
    Recheck,
    Set(Cap, bool),
    AddPath(PathBuf),
    ForgetPath(PathBuf),
    /// The «Пропатчить» button of one install row.
    PatchInstall(PathBuf),
    /// Everything on, in the order that works: the patch, then auto-patch. The
    /// one button a user who is not a programmer needs.
    EnableAll,
    Deactivate,
    #[allow(dead_code)]
    Stop,
}

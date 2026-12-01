//! What the background auto-patch did while nobody was looking.
//!
//! The watchdog patches Antigravity after its updates on its own, and until
//! now said so only in `watchdog.log`. Each event worth a person's attention -
//! a patch put back, a build too new to patch, a write macOS refused - is
//! recorded here (`notices.json`, beside `settings.json`) and, where the system
//! lets a background process do it, shown as a notification at once.
//!
//! Live notifications: macOS through `osascript` (the agent runs in the user's
//! session), Linux through `notify-send` when it is installed. Not Windows: the
//! watchdog task runs with `LogonType S4U`, which has no desktop to show a toast
//! on. Everywhere the window lists the recorded ones the next time it opens
//! («Пока окно было закрыто»), so nothing depends on the live one arriving.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "notices.json";
/// Only the last few: a list the window shows, not a log.
const KEEP: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// Local time it happened («30.11 в 14:05»).
    pub at: String,
    pub text: String,
    /// Needs the user (a build not supported, a write refused), as opposed to
    /// a report that something was done.
    #[serde(default)]
    pub warn: bool,
}

fn path() -> Option<PathBuf> {
    let dir = crate::dns_forwarder::log_dir();
    if dir.as_os_str().is_empty() {
        return None;
    }
    Some(dir.join(FILE_NAME))
}

/// Records a notice and shows it as a system notification where possible.
/// Best effort: neither half may ever stop the patching that produced it.
pub fn record(text: &str, warn: bool) {
    if cfg!(test) {
        return;
    }
    if let Some(p) = path() {
        record_at(&p, text, warn, &crate::client_check::local_label());
    }
    show_system(text);
}

fn record_at(path: &Path, text: &str, warn: bool, at: &str) -> bool {
    let mut list = load_from(path);
    list.push(Notice {
        at: at.to_string(),
        text: text.to_string(),
        warn,
    });
    if list.len() > KEEP {
        list.drain(..list.len() - KEEP);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    serde_json::to_string_pretty(&list)
        .ok()
        .is_some_and(|json| crate::settings::write_replacing(path, &json).is_ok())
}

fn load_from(path: &Path) -> Vec<Notice> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

/// The notices recorded since the window last took them, oldest first; the
/// file is gone afterwards.
///
/// Moved aside before it is read, so a notice the watchdog records meanwhile
/// lands in a new file for next time rather than being deleted unread.
pub fn take() -> Vec<Notice> {
    path().map(|p| take_from(&p)).unwrap_or_default()
}

fn take_from(path: &Path) -> Vec<Notice> {
    let mut taking = path.as_os_str().to_os_string();
    taking.push(format!(".taking.{}", std::process::id()));
    let taking = PathBuf::from(taking);
    if std::fs::rename(path, &taking).is_err() {
        return Vec::new();
    }
    let list = load_from(&taking);
    std::fs::remove_file(&taking).ok();
    list
}

#[cfg(target_os = "macos")]
fn show_system(text: &str) {
    // AppleScript string literal: backslash and quote escaped, nothing else
    // special. An argument, never a shell, so nothing else needs quoting.
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "display notification \"{}\" with title \"{}\"",
        quote(text),
        quote(crate::update::APP_NAME)
    );
    let mut cmd = std::process::Command::new("/usr/bin/osascript");
    cmd.args(["-e", &script]);
    let _ = crate::utils::bounded_output(&mut cmd, std::time::Duration::from_secs(10));
}

#[cfg(all(unix, not(target_os = "macos")))]
fn show_system(text: &str) {
    let mut cmd = std::process::Command::new("notify-send");
    cmd.args(["--app-name", crate::update::APP_NAME, crate::update::APP_NAME, text]);
    let _ = crate::utils::bounded_output(&mut cmd, std::time::Duration::from_secs(10));
}

#[cfg(windows)]
fn show_system(_text: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_are_kept_until_the_window_takes_them_and_only_the_last_few() {
        let dir = std::env::temp_dir().join(format!("ag_notices_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(FILE_NAME);
        assert!(take_from(&file).is_empty());

        assert!(record_at(&file, "Автопатч применил патч: Antigravity Desktop 2.36.0", false, "30.11 в 14:05"));
        assert!(record_at(&file, "Antigravity IDE 2.37.0 пока не поддерживается", true, "30.11 в 14:06"));
        let taken = take_from(&file);
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].at, "30.11 в 14:05");
        assert!(taken[1].warn);
        // Taken once: the next window starts clean.
        assert!(take_from(&file).is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        for i in 0..KEEP + 5 {
            record_at(&file, &format!("{i}"), false, "");
        }
        let taken = take_from(&file);
        assert_eq!(taken.len(), KEEP);
        assert_eq!(taken[0].text, "5");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Shows a real notification on this Mac.
    ///
    ///     cargo test a_live_notification_shows -- --ignored
    #[test]
    #[ignore = "shows a real system notification"]
    #[cfg(target_os = "macos")]
    fn a_live_notification_shows() {
        show_system("Проверка уведомлений: \"кавычки\" и \\ обратная черта");
    }
}

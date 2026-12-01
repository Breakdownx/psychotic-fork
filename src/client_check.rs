//! «Что изменилось с прошлой проверки?» - the versions of the Antigravity
//! clients the «Проверить» button found, compared with the check before it.
//!
//! One local snapshot (`client_snapshot.json`, beside `settings.json`, written
//! the same atomic way) and a short summary. The snapshot is written only once
//! a check has finished, so a check cut short leaves the previous one in place.
//! A version that could not be read is said on its own line and the last known
//! value is carried into the snapshot: a failed read is not an update, and not
//! a client gone.
//!
//! Only the clients' versions are compared here. The fork's own version and its
//! updates are `update.rs` and never appear in this summary.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FILE_NAME: &str = "client_snapshot.json";

/// `agy --version` answers in milliseconds; anything that takes longer is a
/// CLI that is not going to answer, and the check must not hang on it.
const CLI_VERSION_LIMIT: Duration = Duration::from_secs(5);

/// What reading one install's version gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientVersion {
    Known(String),
    Unreadable,
}

/// One install as this check found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// `installs::install_label`: «Antigravity 2.0», «Antigravity IDE», ...
    pub kind: &'static str,
    pub path: PathBuf,
    pub version: ClientVersion,
}

/// What is kept between checks, and across restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub checked_at_unix: u64,
    /// The local time of that check as the window shows it («30.11 в 14:05»).
    /// When the check ran - not when a client was updated, which nobody knows.
    #[serde(default)]
    pub checked_at: String,
    pub installs: Vec<Seen>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub kind: String,
    pub path: PathBuf,
    /// The last version read there; `None` if it has never been readable.
    pub version: Option<String>,
}

impl Seen {
    /// The same install: the same client at the same place. A folder that now
    /// answers as another client is that one gone and the other one found.
    fn is(&self, f: &Found) -> bool {
        self.path == f.path && self.kind == f.kind
    }
}

/// How a summary line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The first check: nothing to compare with yet.
    First,
    Unchanged,
    /// A newer version than last time.
    Updated,
    /// A different version that is not newer - a downgrade, or another build.
    Changed,
    Appeared,
    Gone,
    /// The version of an install could not be read this time.
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub tone: Tone,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub lines: Vec<Line>,
    /// When the check compared against ran, as stored with it.
    pub previous_check: Option<String>,
    /// The new snapshot could not be written: the next check compares against
    /// the previous one again.
    pub save_failed: bool,
}

pub const FIRST_CHECK: &str =
    "Первая проверка сохранена. Здесь появятся изменения после следующей проверки";
pub const NO_CHANGES: &str = "С прошлой проверки изменений нет";

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gender {
    M,
    F,
    N,
}

/// How a client is called in the summary: nominative, genitive and the gender
/// the verb agrees with («обновилась IDE», «обнаружен CLI»).
struct Name {
    nom: String,
    gen: String,
    gender: Gender,
}

fn name(kind: &str) -> Name {
    let (nom, gen, gender) = match kind {
        "Antigravity 2.0" => ("Desktop", "Desktop", Gender::M),
        "Antigravity IDE" => ("IDE", "IDE", Gender::F),
        "Antigravity CLI" => ("CLI", "CLI", Gender::M),
        "Antigravity для VS Code" => ("расширение для VS Code", "расширения для VS Code", Gender::N),
        other => (other, other, Gender::M),
    };
    Name {
        nom: nom.to_string(),
        gen: gen.to_string(),
        gender,
    }
}

fn agree(g: Gender, m: &'static str, f: &'static str, n: &'static str) -> &'static str {
    match g {
        Gender::M => m,
        Gender::F => f,
        Gender::N => n,
    }
}

/// The client as a notification names it on its own («Antigravity Desktop»),
/// where the summary's short «Desktop» would lack context.
pub fn display_name(kind: &str) -> &str {
    match kind {
        "Antigravity 2.0" => "Antigravity Desktop",
        other => other,
    }
}

/// The path as the user knows it: the `.app` rather than its `Contents`, the
/// home folder as `~` (`%LOCALAPPDATA%` and friends on Windows).
pub fn display_path(path: &Path) -> String {
    let shown = if path.file_name().is_some_and(|n| n == "Contents")
        && path
            .parent()
            .and_then(|p| p.extension())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
    {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    crate::utils::mask_path(&shown.display().to_string())
}

// ---------------------------------------------------------------------------
// Comparing
// ---------------------------------------------------------------------------

/// The snapshot this check leaves for the next one, with no comparison: what
/// the first check writes.
fn snapshot_of(now: &[Found], prev: Option<&Snapshot>, at_unix: u64, at: &str) -> Snapshot {
    Snapshot {
        checked_at_unix: at_unix,
        checked_at: at.to_string(),
        installs: now
            .iter()
            .map(|f| Seen {
                kind: f.kind.to_string(),
                path: f.path.clone(),
                version: match &f.version {
                    ClientVersion::Known(v) => Some(v.clone()),
                    // The last known value, so the next check still has
                    // something to compare with.
                    ClientVersion::Unreadable => prev
                        .and_then(|p| p.installs.iter().find(|s| s.is(f)))
                        .and_then(|s| s.version.clone()),
                },
            })
            .collect(),
    }
}

/// Compares this check with the previous one; returns the summary and the
/// snapshot to save for the next check.
pub fn compare(prev: Option<&Snapshot>, now: &[Found], at_unix: u64, at: &str) -> (Summary, Snapshot) {
    let snapshot = snapshot_of(now, prev, at_unix, at);
    let mut changes: Vec<Line> = Vec::new();
    let mut problems: Vec<Line> = Vec::new();
    // An update line is written once all changes are known, because it says
    // «только» when it is the only one.
    let mut updates: Vec<(usize, Name, String, String, String)> = Vec::new();

    let Some(prev) = prev else {
        for f in now {
            if f.version == ClientVersion::Unreadable {
                let who = who(f.kind, &f.path, &[], now);
                problems.push(unreadable_line(&who, None));
            }
        }
        let mut lines = vec![Line {
            tone: Tone::First,
            text: FIRST_CHECK.to_string(),
        }];
        lines.extend(problems);
        return (
            Summary {
                lines,
                previous_check: None,
                save_failed: false,
            },
            snapshot,
        );
    };

    for f in now {
        let n = name(f.kind);
        let label = who(f.kind, &f.path, &prev.installs, now);
        match prev.installs.iter().find(|s| s.is(f)) {
            Some(before) => match (&f.version, &before.version) {
                (ClientVersion::Known(v), Some(p)) if v != p => {
                    if crate::update::is_newer_version(v, p) {
                        updates.push((changes.len(), n, label.nom, p.clone(), v.clone()));
                        changes.push(Line {
                            tone: Tone::Updated,
                            text: String::new(),
                        });
                    } else {
                        changes.push(Line {
                            tone: Tone::Changed,
                            text: format!("Версия {} изменилась · {p} → {v}", label.gen),
                        });
                    }
                }
                (ClientVersion::Unreadable, last) => {
                    problems.push(unreadable_line(&label, last.as_deref()));
                }
                // Same version, or one read for the first time.
                _ => {}
            },
            None => {
                let version = match &f.version {
                    ClientVersion::Known(v) => format!(" · {v}"),
                    ClientVersion::Unreadable => " · версию прочитать не удалось".to_string(),
                };
                let text = if prev.installs.iter().any(|s| s.kind == f.kind) {
                    format!(
                        "Обнаружена ещё одна копия {} ({}){version}",
                        n.gen,
                        display_path(&f.path)
                    )
                } else {
                    format!(
                        "Впервые {} {}{version}",
                        agree(n.gender, "обнаружен", "обнаружена", "обнаружено"),
                        label.nom
                    )
                };
                changes.push(Line {
                    tone: Tone::Appeared,
                    text,
                });
            }
        }
    }

    for before in &prev.installs {
        if now.iter().any(|f| before.is(f)) {
            continue;
        }
        let n = name(&before.kind);
        let text = if now.iter().any(|f| f.kind == before.kind) {
            format!(
                "Копия {} больше не обнаружена ({})",
                n.gen,
                display_path(&before.path)
            )
        } else {
            let label = who(&before.kind, &before.path, &prev.installs, now);
            format!(
                "{} больше не {}",
                label.nom,
                agree(n.gender, "обнаружен", "обнаружена", "обнаружено")
            )
        };
        changes.push(Line {
            tone: Tone::Gone,
            text,
        });
    }

    // «Обновилась только IDE»: the one change of this check, with other
    // clients there that did not change.
    let only = changes.len() == 1 && now.len() > 1;
    for (index, n, who_nom, from, to) in updates {
        let verb = agree(n.gender, "Обновился", "Обновилась", "Обновилось");
        let only = if only { " только" } else { "" };
        changes[index].text = format!("{verb}{only} {who_nom} · {from} → {to}");
    }

    let mut lines = if changes.is_empty() {
        vec![Line {
            tone: Tone::Unchanged,
            text: NO_CHANGES.to_string(),
        }]
    } else {
        changes
    };
    lines.extend(problems);
    let previous_check = Some(prev.checked_at.clone()).filter(|s| !s.is_empty());
    (
        Summary {
            lines,
            previous_check,
            save_failed: false,
        },
        snapshot,
    )
}

struct Who {
    nom: String,
    gen: String,
}

/// The client's name, with its path when there is more than one copy of that
/// client in this check or the last one - otherwise «обновилась IDE» could be
/// either of them.
fn who(kind: &str, path: &Path, before: &[Seen], now: &[Found]) -> Who {
    let n = name(kind);
    let mut paths: Vec<&Path> = before
        .iter()
        .filter(|s| s.kind == kind)
        .map(|s| s.path.as_path())
        .chain(now.iter().filter(|f| f.kind == kind).map(|f| f.path.as_path()))
        .collect();
    paths.sort();
    paths.dedup();
    if paths.len() > 1 {
        let at = display_path(path);
        Who {
            nom: format!("{} ({at})", n.nom),
            gen: format!("{} ({at})", n.gen),
        }
    } else {
        Who {
            nom: n.nom,
            gen: n.gen,
        }
    }
}

fn unreadable_line(who: &Who, last: Option<&str>) -> Line {
    Line {
        tone: Tone::Unreadable,
        text: match last {
            Some(v) => format!(
                "Версию {} прочитать не удалось · для сравнения сохранена {v}",
                who.gen
            ),
            None => format!("Версию {} прочитать не удалось", who.gen),
        },
    }
}

// ---------------------------------------------------------------------------
// The snapshot on disk
// ---------------------------------------------------------------------------

fn path() -> Option<PathBuf> {
    let dir = crate::dns_forwarder::log_dir();
    if dir.as_os_str().is_empty() {
        return None;
    }
    Some(dir.join(FILE_NAME))
}

/// The previous check, or `None` for none (or a file that does not parse:
/// the check then counts as the first one and writes a good file).
pub fn load() -> Option<Snapshot> {
    load_from(&path()?)
}

fn load_from(path: &Path) -> Option<Snapshot> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

pub fn save(snapshot: &Snapshot) -> bool {
    path().is_some_and(|p| save_to(&p, snapshot))
}

fn save_to(path: &Path, snapshot: &Snapshot) -> bool {
    if let Some(dir) = path.parent() {
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    match serde_json::to_string_pretty(snapshot) {
        Ok(json) => crate::settings::write_replacing(path, &json).is_ok(),
        Err(_) => false,
    }
}

/// The local time of a check, as stored with it and shown beside the summary.
pub fn local_label() -> String {
    crate::utils::local_clock().map_or_else(String::new, |c| {
        format!(
            "{:02}.{:02} в {:02}:{:02}",
            c.day,
            c.month,
            c.second_of_day / 3600,
            (c.second_of_day / 60) % 60
        )
    })
}

// ---------------------------------------------------------------------------
// Reading a client's version
// ---------------------------------------------------------------------------

/// The version of the install at `path`, of the client `kind` - read from the
/// files it ships with, or for the CLI from `agy --version`.
pub fn read(install: &Path, kind: &str) -> ClientVersion {
    let found = match kind {
        "Antigravity CLI" => cli_version(install),
        "Antigravity для VS Code" => crate::installs::vscode_extension_version(),
        _ => app_version(install),
    };
    match found.and_then(|v| clean(&v)) {
        Some(v) => ClientVersion::Known(v),
        None => ClientVersion::Unreadable,
    }
}

/// A version is digits and dots with an optional suffix, short; anything else
/// read out of a file is not one.
fn clean(raw: &str) -> Option<String> {
    let v = raw.trim().trim_start_matches(['v', 'V']);
    let ok = !v.is_empty()
        && v.len() <= 40
        && v.starts_with(|c: char| c.is_ascii_digit())
        && v.contains('.')
        && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'));
    ok.then(|| v.to_string())
}

/// The first version-looking word of `agy --version`.
fn cli_version(install: &Path) -> Option<String> {
    let bin = ["agy.exe", "agy"]
        .iter()
        .map(|n| install.join(n))
        .find(|p| p.is_file())?;
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--version").stdin(std::process::Stdio::null());
    let out = crate::utils::bounded_output(crate::utils::no_window(&mut cmd), CLI_VERSION_LIMIT)?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    first_version_word(&text)
}

fn first_version_word(text: &str) -> Option<String> {
    text.split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')')
        .find_map(clean)
}

/// Desktop and IDE: the bundle's Info.plist on macOS, the app's product.json or
/// package.json elsewhere (and inside app.asar for Desktop).
fn app_version(install: &Path) -> Option<String> {
    if let Some(v) = std::fs::read_to_string(install.join("Info.plist"))
        .ok()
        .and_then(|t| plist_string(&t, "CFBundleShortVersionString"))
    {
        return Some(v);
    }
    let resources = if install.join("Resources").is_dir() {
        install.join("Resources")
    } else {
        install.join("resources")
    };
    let app = resources.join("app");
    for (file, keys) in [
        ("product.json", &["antigravityVersion", "productVersion"][..]),
        ("package.json", &["version"][..]),
    ] {
        if let Some(v) = std::fs::read(app.join(file))
            .ok()
            .and_then(|b| json_version(&b, keys))
        {
            return Some(v);
        }
    }
    crate::asar::read_asar_entry(&resources.join("app.asar"), "package.json")
        .and_then(|b| json_version(&b, &["version"]))
}

fn json_version(bytes: &[u8], keys: &[&str]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    keys.iter()
        .find_map(|k| value.get(*k).and_then(|v| v.as_str()).map(str::to_string))
}

/// The `<string>` after `<key>key</key>` in an XML plist. A binary plist has
/// none, and reads as no version.
fn plist_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let rest = text[text.find(&needle)? + needle.len()..].trim_start();
    let rest = rest.strip_prefix("<string>")?;
    let value = rest[..rest.find("</string>")?].trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDE: &str = "Antigravity IDE";
    const DESKTOP: &str = "Antigravity 2.0";
    const CLI: &str = "Antigravity CLI";

    fn found(kind: &'static str, path: &str, version: Option<&str>) -> Found {
        Found {
            kind,
            path: PathBuf::from(path),
            version: version.map_or(ClientVersion::Unreadable, |v| ClientVersion::Known(v.into())),
        }
    }

    fn texts(s: &Summary) -> Vec<&str> {
        s.lines.iter().map(|l| l.text.as_str()).collect()
    }

    fn three(ide: &str) -> Vec<Found> {
        vec![
            found(DESKTOP, "/Applications/Antigravity.app/Contents", Some("2.35.2")),
            found(IDE, "/Applications/Antigravity IDE.app/Contents", Some(ide)),
            found(CLI, "/opt/agy/bin", Some("1.5.12")),
        ]
    }

    #[test]
    fn the_first_check_is_saved_and_says_so() {
        let (summary, snap) = compare(None, &three("2.35.1"), 100, "30.11 в 14:05");
        assert_eq!(texts(&summary), [FIRST_CHECK]);
        assert_eq!(summary.lines[0].tone, Tone::First);
        assert_eq!(snap.installs.len(), 3);
        assert_eq!(snap.installs[1].version.as_deref(), Some("2.35.1"));
        assert_eq!(snap.checked_at, "30.11 в 14:05");
    }

    #[test]
    fn a_check_with_nothing_changed_says_one_line() {
        let (_, first) = compare(None, &three("2.35.1"), 100, "30.11 в 14:05");
        let (summary, snap) = compare(Some(&first), &three("2.35.1"), 200, "30.11 в 15:00");
        assert_eq!(texts(&summary), [NO_CHANGES]);
        assert_eq!(summary.previous_check.as_deref(), Some("30.11 в 14:05"));
        assert_eq!(snap.checked_at_unix, 200);
    }

    #[test]
    fn only_the_ide_updated() {
        let (_, first) = compare(None, &three("2.35.1"), 100, "");
        let (summary, _) = compare(Some(&first), &three("2.35.2"), 200, "");
        assert_eq!(texts(&summary), ["Обновилась только IDE · 2.35.1 → 2.35.2"]);
        assert_eq!(summary.lines[0].tone, Tone::Updated);
    }

    #[test]
    fn a_lower_version_is_a_change_not_an_update() {
        let (_, first) = compare(None, &three("2.35.2"), 100, "");
        let (summary, _) = compare(Some(&first), &three("2.35.1"), 200, "");
        assert_eq!(texts(&summary), ["Версия IDE изменилась · 2.35.2 → 2.35.1"]);
        assert_eq!(summary.lines[0].tone, Tone::Changed);
    }

    #[test]
    fn two_updates_drop_the_word_only_and_agree_in_gender() {
        let (_, first) = compare(None, &three("2.35.1"), 100, "");
        let mut now = three("2.35.2");
        now[0].version = ClientVersion::Known("2.36.0".into());
        let (summary, _) = compare(Some(&first), &now, 200, "");
        assert_eq!(
            texts(&summary),
            ["Обновился Desktop · 2.35.2 → 2.36.0", "Обновилась IDE · 2.35.1 → 2.35.2"]
        );
    }

    #[test]
    fn appearing_and_disappearing_clients() {
        let before = vec![
            found(DESKTOP, "/Applications/Antigravity.app/Contents", Some("2.35.2")),
            found(IDE, "/Applications/Antigravity IDE.app/Contents", Some("2.35.2")),
        ];
        let (_, first) = compare(None, &before, 100, "");
        let now = vec![
            found(IDE, "/Applications/Antigravity IDE.app/Contents", Some("2.35.2")),
            found(CLI, "/opt/agy/bin", Some("1.5.12")),
        ];
        let (summary, _) = compare(Some(&first), &now, 200, "");
        assert_eq!(
            texts(&summary),
            ["Впервые обнаружен CLI · 1.5.12", "Desktop больше не обнаружен"]
        );
    }

    #[test]
    fn copies_of_one_client_are_told_apart_by_path() {
        let before = vec![
            found(IDE, "/Applications/Antigravity IDE.app/Contents", Some("2.35.1")),
            found(IDE, "/opt/ide", Some("2.35.1")),
        ];
        let (_, first) = compare(None, &before, 100, "");
        let mut now = before.clone();
        now[1].version = ClientVersion::Known("2.35.2".into());
        let (summary, _) = compare(Some(&first), &now, 200, "");
        assert_eq!(texts(&summary), ["Обновилась только IDE (/opt/ide) · 2.35.1 → 2.35.2"]);

        // One copy gone, a new one found, while another copy stays.
        let now = vec![
            found(IDE, "/Applications/Antigravity IDE.app/Contents", Some("2.35.1")),
            found(IDE, "/srv/ide", Some("2.35.2")),
        ];
        let (summary, _) = compare(Some(&first), &now, 200, "");
        assert_eq!(
            texts(&summary),
            [
                "Обнаружена ещё одна копия IDE (/srv/ide) · 2.35.2",
                "Копия IDE больше не обнаружена (/opt/ide)",
            ]
        );
    }

    #[test]
    fn an_unreadable_version_is_neither_an_update_nor_a_client_gone() {
        let (_, first) = compare(None, &three("2.35.1"), 100, "");
        let mut now = three("2.35.1");
        now[1].version = ClientVersion::Unreadable;
        let (summary, snap) = compare(Some(&first), &now, 200, "");
        assert_eq!(
            texts(&summary),
            [
                NO_CHANGES,
                "Версию IDE прочитать не удалось · для сравнения сохранена 2.35.1",
            ]
        );
        assert_eq!(summary.lines[1].tone, Tone::Unreadable);
        // The last known value goes on, so the next good read compares to it.
        assert_eq!(snap.installs[1].version.as_deref(), Some("2.35.1"));
        let (summary, _) = compare(Some(&snap), &three("2.35.2"), 300, "");
        assert_eq!(texts(&summary), ["Обновилась только IDE · 2.35.1 → 2.35.2"]);
    }

    #[test]
    fn the_snapshot_survives_a_restart_and_a_broken_file_is_a_first_check() {
        let dir = std::env::temp_dir().join(format!("ag_client_snapshot_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(FILE_NAME);
        assert_eq!(load_from(&file), None);

        let (_, first) = compare(None, &three("2.35.1"), 100, "30.11 в 14:05");
        assert!(save_to(&file, &first));
        // A new process: only the file is left.
        let read_back = load_from(&file).expect("saved snapshot");
        assert_eq!(read_back, first);
        let (summary, _) = compare(Some(&read_back), &three("2.35.2"), 200, "");
        assert_eq!(texts(&summary), ["Обновилась только IDE · 2.35.1 → 2.35.2"]);
        // No temp file left beside it.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(load_from(&file), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn versions_are_read_from_plist_json_and_cli_output() {
        let plist = "<dict>\n\t<key>CFBundleShortVersionString</key>\n\t<string>2.36.0</string>\n</dict>";
        assert_eq!(plist_string(plist, "CFBundleShortVersionString").as_deref(), Some("2.36.0"));
        assert_eq!(plist_string(plist, "CFBundleVersion"), None);
        assert_eq!(json_version(br#"{"version":"2.35.2"}"#, &["version"]).as_deref(), Some("2.35.2"));
        assert_eq!(first_version_word("1.5.12\n").as_deref(), Some("1.5.12"));
        assert_eq!(first_version_word("agy version v1.5.12 (abc)").as_deref(), Some("1.5.12"));
        assert_eq!(first_version_word("usage: agy"), None);
        assert_eq!(clean("<html>"), None);
    }

    #[test]
    fn an_install_with_no_version_files_reads_as_unreadable() {
        let dir = std::env::temp_dir().join(format!("ag_client_version_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("resources").join("app")).unwrap();
        assert_eq!(read(&dir, IDE), ClientVersion::Unreadable);
        std::fs::write(dir.join("resources/app/package.json"), r#"{"version":"2.35.2"}"#).unwrap();
        assert_eq!(read(&dir, IDE), ClientVersion::Known("2.35.2".into()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_bundle_is_shown_as_the_app() {
        assert_eq!(
            display_path(Path::new("/Applications/Antigravity IDE.app/Contents")),
            "/Applications/Antigravity IDE.app"
        );
    }
}

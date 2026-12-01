//! Shared installation labels and scanning state.

use eframe::egui;

use crate::gui::{theme, widgets, App};
use crate::ops::InstallRow;

/// System Settings → Privacy & Security → App Management.
#[cfg(target_os = "macos")]
const APP_MANAGEMENT_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AppBundles";

/// The App Management note, and on macOS a button straight to that setting.
/// Coming back to the window after pressing it re-checks the installs, so the
/// note goes away by itself once the permission is on.
pub(super) fn app_management_hint(app: &mut App, ui: &mut egui::Ui, note: &str) {
    widgets::hint(ui, note);
    #[cfg(target_os = "macos")]
    if widgets::ghost(ui, "Открыть «Управление приложениями»")
        .on_hover_text(
            "Откроет нужный раздел Системных настроек. Когда вернётесь в это окно, \
             анлокер сам проверит установки заново.",
        )
        .clicked()
    {
        crate::utils::open_url(APP_MANAGEMENT_URL);
        app.recheck_on_focus = true;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// Everything the verdict is made of, read off the window's own state.
pub(super) fn install_name(row: &InstallRow) -> &'static str {
    match row.label {
        "Antigravity 2.0" => "Antigravity · настольное приложение",
        name => name,
    }
}

pub(super) fn patch_label(row: &InstallRow) -> &'static str {
    match row.patched {
        Some(true) => "Патч применён",
        _ if row.unsupported => "Версия не поддерживается",
        Some(false) => "Патч не подтверждён",
        None => "Ещё не проверено",
    }
}

pub(super) fn status_color(row: &InstallRow, colors: &theme::Palette) -> egui::Color32 {
    match row.patched {
        Some(true) => colors.ok,
        _ if row.unsupported => colors.bad,
        Some(false) => colors.warn,
        None => colors.muted,
    }
}

/// What to do about an unsupported install, under the list: there is nothing
/// to retry, only an unlocker update to wait for.
pub(super) fn unsupported_note(row: &InstallRow) -> Option<String> {
    if !row.unsupported || row.patched == Some(true) {
        return None;
    }
    let version = match &row.version {
        Some(crate::ops::ClientVersion::Known(v)) => format!(" {v}"),
        _ => String::new(),
    };
    Some(format!(
        "{}{version} пока не поддерживается этой версией анлокера: в файлах клиента \
         нет места, которое она умеет патчить. Повторять не нужно — дождитесь новой \
         версии Antigravity Unlocker, о ней сообщит строка сверху окна.",
        install_name(row)
    ))
}

pub(super) fn scanning(ui: &mut egui::Ui) {
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add(
                egui::Spinner::new()
                    .size(16.0)
                    .color(theme::palette(ui).accent),
            );
            ui.label("Проверяем установленные приложения…");
        });
    });
}

//! Shared installation labels and scanning state.

use eframe::egui;

use crate::gui::{theme, widgets, App};
use crate::ops::{AppManagementNote, InstallRow};

/// System Settings → Privacy & Security → App Management.
#[cfg(target_os = "macos")]
const APP_MANAGEMENT_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AppBundles";

/// The App Management refusal, and on macOS a button straight to that setting.
/// Drawn as an error and above everything it explains: as grey text under the
/// switch it was missed, and the patch looked like it had silently failed.
/// Coming back to the window after pressing it re-checks the installs, so the
/// note goes away by itself once the permission is on.
pub(super) fn app_management_alert(app: &mut App, ui: &mut egui::Ui, note: &AppManagementNote) {
    let pressed = draw_app_management_alert(ui, note);
    #[cfg(target_os = "macos")]
    if pressed {
        crate::utils::open_url(APP_MANAGEMENT_URL);
        app.recheck_on_focus = true;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, pressed);
}

/// True when the button to the setting was pressed; never off macOS.
fn draw_app_management_alert(ui: &mut egui::Ui, note: &AppManagementNote) -> bool {
    widgets::alert(ui, &note.title, |ui| {
        ui.label(egui::RichText::new(&note.detail).size(13.5));
        cfg!(target_os = "macos")
            && widgets::primary(ui, "Открыть «Управление приложениями»", true)
                .on_hover_text(
                    "Откроет нужный раздел Системных настроек. Когда вернётесь в это окно, \
                     анлокер сам проверит установки заново.",
                )
                .clicked()
    })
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

#[cfg(test)]
mod tests {
    use super::draw_app_management_alert;
    use crate::gui::theme;
    use crate::ops::AppManagementNote;
    use eframe::egui;

    /// The refusal reads as an error: its title is in the error color, not the
    /// grey of a hint, and the box around it is edged in the same red.
    #[test]
    fn an_app_management_refusal_is_drawn_as_an_error() {
        let note = AppManagementNote {
            title: "Патч не установился: нужно разрешение macOS".into(),
            detail: "Что сделать".into(),
        };
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut bad = None;
        let output = ctx.run_ui(Default::default(), |ui| {
            bad = Some(theme::palette(ui).bad);
            egui::CentralPanel::default().show(ui, |ui| draw_app_management_alert(ui, &note));
        });
        let bad = bad.unwrap();
        let mut title_red = false;
        let mut edged = false;
        for shape in &output.shapes {
            match &shape.shape {
                egui::Shape::Text(t) if t.galley.text().contains(&note.title) => {
                    title_red = t.galley.job.sections.iter().all(|s| s.format.color == bad);
                }
                egui::Shape::Rect(r) if r.stroke.color == bad => edged = true,
                _ => {}
            }
        }
        output.drop_without_applying_deltas();
        assert!(title_red && edged, "title {title_red}, edge {edged}");
    }

    /// A glyph no face has is drawn as an empty box. Only for glyphs outside the
    /// emoji face: egui takes that box from it, and so `has_glyph` is false for
    /// everything in it, the title's warning sign included.
    #[test]
    fn the_ui_face_has_the_arrow() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let output = ctx.run_ui(Default::default(), |_| {});
        output.drop_without_applying_deltas();
        let font = egui::FontId::proportional(14.0);
        for glyph in ['→', 'Ж'] {
            assert!(ctx.fonts_mut(|f| f.has_glyph(&font, glyph)), "{glyph}");
        }
    }
}

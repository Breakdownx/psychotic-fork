//! The desktop GUI.
//!
//! A compact native window for patch controls and the journal.
//! Nothing here blocks — system work
//! goes to the `ops` worker and comes back as status snapshots and log lines.

mod icon;
mod main_view;
pub(crate) mod renderer;
mod theme;
mod widgets;

use eframe::egui;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use crate::journal::Journal;
use crate::ops::{self, Cmd, Event, Status, Worker};
use crate::settings::Settings;
use crate::update::{self, ReleaseInfo};

const WIN_W: f32 = 680.0;
const WIN_H: f32 = 435.0;

/// The one-click update, as the banner shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateStep {
    Idle,
    Downloading,
    /// Downloaded, checked and opened; what the user does next.
    Opened(String),
    Failed(String),
}

/// «Проверить маршрут к Google», as the overview card shows it.
pub(crate) enum RouteCheck {
    Idle,
    Running(Receiver<crate::route_check::Report>),
    Done {
        report: crate::route_check::Report,
        at: Instant,
    },
}

/// A refusal this recent starts the route check by itself, unless one ran
/// within `AUTO_CHECK_GAP`: the question a fresh 400 raises is "which way did
/// that request leave", and the answer goes stale as the VPN reconnects.
///
/// Five minutes, not less: a blocked client's background polls are refused
/// every few seconds, and each check is two HTTPS probes and an `lsof`.
const AUTO_CHECK_GAP: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, PartialEq, Eq)]
enum Screen {
    Main,
    Deactivated,
}

pub struct App {
    screen: Screen,

    /// Raised once a newer release is on GitHub and retained across pages.
    update: Option<ReleaseInfo>,
    update_rx: Receiver<ReleaseInfo>,
    /// Where the one-click update is.
    update_step: UpdateStep,
    download_rx: Option<Receiver<Result<std::path::PathBuf, String>>>,

    worker: Worker,
    events: Receiver<Event>,
    status: Option<Status>,
    /// What the last «Проверить» found changed; shown above the overview list
    /// until the next check.
    check: Option<ops::CheckSummary>,
    /// What the background auto-patch recorded while the window was closed
    /// (`notices`), shown on «Обзор» until the user dismisses it.
    notices: Vec<crate::notices::Notice>,
    /// The client's own log, as the gate watcher last read it, and when: the
    /// window ages the copy rather than being sent a fresh one every tick.
    gate: crate::gate::View,
    gate_at: Instant,
    gate_rx: Receiver<crate::gate::Signal>,
    route: RouteCheck,
    /// Set by a fresh refusal while draining, acted on with the context in hand.
    wants_route_check: bool,
    /// The API answers already written to the journal in this run of
    /// refusals; cleared when the refusals stop, so the next run is told again.
    logged_answers: Vec<crate::ls_log::Refusal>,

    log: Journal,
    /// Ctrl+A over the journal. Our own, because egui's label selection is per
    /// galley and the journal is one label per line.
    log_all_selected: bool,
    busy: Option<String>,
    main_view: main_view::ViewState,
    path_dialog: Option<String>,
    path_dialog_error: Option<String>,
    /// Set by the App Management button: re-check the installs the next time
    /// the window gets focus back, i.e. when the user returns from Settings.
    recheck_on_focus: bool,
    /// Whether the window had focus last frame, to see it come back.
    was_focused: bool,
    /// Frames drawn so far, up to the few it takes to call the renderer proven
    /// (`renderer::confirm`).
    frames: u8,
    theme: crate::settings::ThemeMode,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        if let Some(rs) = cc.wgpu_render_state.as_ref() {
            renderer::watch_device(&rs.device);
        }

        let (up_tx, update_rx) = channel();
        let up_ctx = cc.egui_ctx.clone();
        update::spawn_watch(up_tx, Box::new(move || up_ctx.request_repaint()));

        // The worker wakes the UI itself: egui sleeps until something asks it to
        // repaint, so an event that only lands in a channel is an event the user
        // never sees.
        let (ev_tx, events) = channel();
        let ctx = cc.egui_ctx.clone();
        let worker = ops::spawn(ev_tx, Box::new(move || ctx.request_repaint()));

        // The worker owns settings changes; the GUI reads the saved theme.
        let settings = Settings::load();
        theme::set_preference(&cc.egui_ctx, settings.theme);
        worker.send(Cmd::UiReady);
        // Refusals and answers in Antigravity's log, for the «Доступ к Google»
        // card. The watcher's VPN re-measure requests are for the Windows DNS
        // layer and are not acted on here.
        let (gate_tx, gate_rx) = channel();
        let gate_ctx = cc.egui_ctx.clone();
        crate::gate::spawn_watch(gate_tx, Box::new(move || gate_ctx.request_repaint()));
        // Taken once per window: the journal keeps them, the card can be closed.
        let notices = crate::notices::take();
        let mut log = Journal::default();
        for n in &notices {
            let level = if n.warn { ops::Level::Warn } else { ops::Level::Info };
            log.push(level, format!("Пока окно было закрыто ({}): {}", n.at, n.text));
        }
        Self {
            screen: Screen::Main,
            update: None,
            update_rx,
            update_step: UpdateStep::Idle,
            download_rx: None,
            worker,
            events,
            status: None,
            check: None,
            notices,
            gate: crate::gate::View::default(),
            gate_at: Instant::now(),
            gate_rx,
            route: RouteCheck::Idle,
            wants_route_check: false,
            logged_answers: Vec::new(),
            log,
            log_all_selected: false,
            busy: None,
            main_view: main_view::ViewState::default(),
            path_dialog: None,
            path_dialog_error: None,
            recheck_on_focus: false,
            was_focused: true,
            frames: 0,
            theme: settings.theme,
        }
    }

    fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    /// The update banner remains available above the main controls.
    ///
    /// Where the release has this platform's file, one click downloads it,
    /// checks its digest and opens it: the DMG mounts in Finder, the exe starts
    /// and closes this window. Otherwise - Linux, a release named another way,
    /// a failed download - the release page opens, as it always did.
    fn update_banner(&mut self, ui: &mut egui::Ui) {
        let Some(rel) = self.update.clone() else { return };
        let colors = theme::palette(ui);
        let version = rel.display_version().to_string();
        let asset = update::platform_asset(&rel).cloned();

        match &self.update_step {
            UpdateStep::Downloading => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(format!("Скачиваем {} {version}…", update::APP_NAME));
                });
                ui.add_space(10.0);
                return;
            }
            UpdateStep::Opened(note) => {
                widgets::hint(ui, note);
                ui.add_space(10.0);
                return;
            }
            UpdateStep::Failed(error) => {
                let error = error.clone();
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Не удалось установить обновление: {error}."))
                            .color(colors.warn),
                    );
                    if widgets::ghost(ui, "Открыть страницу релиза").clicked() {
                        crate::utils::open_url(&update::releases_latest_url());
                    }
                });
                ui.add_space(10.0);
                return;
            }
            UpdateStep::Idle => {}
        }

        // Named as the fork's own: this is an update of this application, never
        // of Desktop, IDE or CLI, whose versions the overview shows.
        let action = if asset.is_some() { " · Скачать и установить" } else { "" };
        let label = format!(
            "⬆  Доступна новая версия {} — {version}{action}",
            update::APP_NAME
        );
        let btn = egui::Button::new(egui::RichText::new(label).color(colors.on_accent))
            .fill(colors.accent)
            .corner_radius(egui::CornerRadius::same(theme::RADIUS_SMALL))
            .min_size(egui::vec2(ui.available_width(), 32.0));
        let clicked = ui
            .add_enabled(!self.is_busy(), btn)
            .on_hover_text(format!(
                "Обновление самого анлокера (у вас {}). Версии Desktop, IDE и CLI оно не меняет.",
                update::app_title()
            ))
            .clicked();
        if clicked {
            match asset {
                Some(asset) => self.start_download(asset, ui.ctx().clone()),
                // Always /latest, never the tag URL from the API response: the
                // point is to land the user on whatever is newest when they
                // click, not on the release this process saw hours ago.
                None => crate::utils::open_url(&update::releases_latest_url()),
            }
        }
        ui.add_space(10.0);
    }

    fn start_download(&mut self, asset: update::ReleaseAsset, ctx: egui::Context) {
        let (tx, rx) = channel();
        self.download_rx = Some(rx);
        self.update_step = UpdateStep::Downloading;
        let spawned = std::thread::Builder::new()
            .name("update-download".into())
            .spawn(move || {
                let result = update::download(&asset, &update::downloads_dir())
                    .and_then(|path| update::open_downloaded(&path).map(|()| path));
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.update_step = UpdateStep::Failed("не удалось запустить загрузку".into());
        }
    }

    /// Starts «Проверить маршрут к Google» on its own thread: DNS, route
    /// lookups and two HTTPS probes take seconds.
    pub(crate) fn start_route_check(&mut self, ctx: &egui::Context) {
        if matches!(self.route, RouteCheck::Running(_)) {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("route-check".into())
            .spawn(move || {
                let _ = tx.send(crate::route_check::run());
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.route = RouteCheck::Running(rx);
        }
    }

    /// The route check finished: kept for the card and written to the journal,
    /// which is what a user copies into a support thread.
    fn route_checked(&mut self, report: crate::route_check::Report) {
        self.route = RouteCheck::Done {
            report,
            at: Instant::now(),
        };
        let RouteCheck::Done { report, .. } = &self.route else {
            return;
        };
        let advice = report.advice_when(main_view::refused_at_check(self));
        let lines = report.lines();
        let level = if advice.ok { ops::Level::Ok } else { ops::Level::Warn };
        self.log.push(level, format!("Маршрут к Google: {}", advice.title));
        for line in lines {
            self.log.push(ops::Level::Info, line);
        }
        if !advice.ok {
            self.log.push(ops::Level::Info, advice.detail);
        }
    }

    /// The user went to System Settings from the App Management note; now the
    /// window has focus again, so ask whether macOS lets the patch in now.
    fn recheck_when_back(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if focused && !self.was_focused && self.recheck_on_focus && !self.is_busy() {
            self.recheck_on_focus = false;
            self.busy = Some("Проверка установок".into());
            self.worker.send(Cmd::Recheck);
        }
        self.was_focused = focused;
    }

    fn drain_events(&mut self) {
        while let Ok(rel) = self.update_rx.try_recv() {
            self.update = Some(rel);
        }
        if let Some(rx) = &self.download_rx {
            if let Ok(result) = rx.try_recv() {
                self.download_rx = None;
                self.update_step = match result {
                    Ok(path) => {
                        let shown = crate::utils::mask_path(&path.display().to_string());
                        self.log.push(ops::Level::Ok, format!("Обновление скачано и проверено: {shown}"));
                        UpdateStep::Opened(if cfg!(windows) {
                            "Новая версия запущена, это окно закроется само. Файл сохранён в «Загрузках»."
                                .to_string()
                        } else {
                            format!(
                                "Образ открыт в Finder. Закройте это окно, затем перетащите {} \
                                 из образа в «Программы» с заменой и откройте приложение снова.",
                                update::APP_NAME
                            )
                        })
                    }
                    Err(e) => {
                        self.log.push(ops::Level::Warn, format!("Обновление не установлено: {e}"));
                        UpdateStep::Failed(e)
                    }
                };
            }
        }
        while let Ok(signal) = self.gate_rx.try_recv() {
            if let crate::gate::Signal::Gate(view) = signal {
                let fresh = view.seen.is_some()
                    && match &self.route {
                        RouteCheck::Idle => true,
                        RouteCheck::Running(_) => false,
                        RouteCheck::Done { at, .. } => at.elapsed() >= AUTO_CHECK_GAP,
                    };
                // What the API answered, each distinct answer once per run of
                // refusals: a blocked client's background polls are refused
                // every few seconds with the same words.
                if view.seen.is_none() {
                    self.logged_answers.clear();
                }
                for (_, answer) in view.refusal_answers.iter().rev() {
                    if !self.logged_answers.contains(answer) {
                        self.log
                            .push(ops::Level::Warn, format!("Ответ API Google — {}", answer.text()));
                        self.logged_answers.push(answer.clone());
                    }
                }
                if view.seen.is_some()
                    && self.gate.seen.is_none()
                    && view.refusal_answers.is_empty()
                {
                    self.log.push(
                        ops::Level::Warn,
                        "API Google отказал Antigravity по региону".into(),
                    );
                }
                self.gate = view;
                self.gate_at = Instant::now();
                if fresh {
                    self.wants_route_check = true;
                }
            }
        }
        if let RouteCheck::Running(rx) = &self.route {
            if let Ok(report) = rx.try_recv() {
                self.route_checked(report);
            }
        }
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                Event::Log(level, line) => self.log.push(level, line),
                Event::Status(status) => self.status = Some(*status),
                Event::Busy(what) => self.busy = what,
                Event::Checked(summary) => self.check = Some(*summary),
                Event::Deactivated => {
                    self.busy = None;
                    self.screen = Screen::Deactivated;
                }
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // By the third pass two frames have been presented, which is where a
        // renderer that was going to fail at the swap chain has failed. egui
        // would otherwise sleep after the first one, so it is asked for more.
        if self.frames < 3 {
            if self.frames == 1 {
                renderer::dev_break_frame();
            }
            self.frames += 1;
            ui.ctx().request_repaint();
        } else if self.frames == 3 {
            self.frames += 1;
            renderer::confirm();
        }
        self.drain_events();
        if std::mem::take(&mut self.wants_route_check) {
            self.start_route_check(ui.ctx());
        }
        self.recheck_when_back(ui.ctx());

        match self.screen {
            Screen::Main => {
                main_view::view(self, ui);
                main_view::path_dialog(self, &ui.ctx().clone());
            }
            Screen::Deactivated => {
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::new()
                            .fill(theme::palette(ui).bg)
                            .inner_margin(22),
                    )
                    .show(ui, |ui| {
                        widgets::card(ui, |ui| {
                            ui.heading("Анлокер полностью деактивирован");
                            ui.label("Патчи, обход ошибки 400 и фоновые службы удалены.");
                            if widgets::primary(ui, "Закрыть", true).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                    });
            }
        }
    }
}

/// Opens the window. Returns only when the user closes it.
///
/// Renderers are tried down `renderer::CHAIN` — on Windows DirectX 12, then
/// DirectX 12 on the software rasteriser, then OpenGL — starting from whatever
/// the last start on this machine learned (`renderer::first`). An error moves
/// to the next one in this process; a panic or a crash inside a driver moves to
/// it on the next start (see `renderer`). Falling back costs nothing at runtime
/// and is the difference between "it starts on other PCs" and a support thread.
pub fn run() -> Result<(), String> {
    fn options(kind: renderer::Kind) -> eframe::NativeOptions {
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([WIN_W, WIN_H])
                // Width is fixed: the layout is built for one width, and
                // only the height is the user's to change.
                .with_min_inner_size([WIN_W, 350.0])
                .with_max_inner_size([WIN_W, 4000.0])
                .with_maximize_button(false)
                .with_title(title())
                .with_icon(icon::window_icon()),
            renderer: kind.renderer(),
            wgpu_options: kind.wgpu_options(),
            ..Default::default()
        }
    }

    renderer::install();
    let mut failures: Vec<String> = Vec::new();
    let mut kind = Some(renderer::first());
    while let Some(k) = kind {
        renderer::attempting(k);
        match eframe::run_native(
            &title(),
            options(k),
            Box::new(|cc| Ok(Box::new(App::new(cc)))),
        ) {
            Ok(()) => return Ok(()),
            // No display to open a window on at all: no X server or Wayland
            // compositor, or one this user may not use (`sudo` — "Authorization
            // required"). Not a renderer's failure, so the next one would fail
            // the same way, and winit would refuse it anyway: an event loop
            // cannot be created twice in one process ("EventLoop can't be
            // recreated", which is all the second attempt used to report).
            Err(e @ eframe::Error::WinitEventLoop(_)) => {
                renderer::forget();
                return Err(format!(
                    "нет доступа к графическому дисплею: {}",
                    without_source_location(&e.to_string())
                ));
            }
            Err(e) => failures.push(format!("{}: {e}", k.label())),
        }
        kind = k.next();
    }
    // Nothing opened, and every renderer said why rather than crashing: that
    // says more about this start (a session with no desktop) than about the
    // machine, so the next start gets the whole chain again.
    renderer::forget();
    Err(format!("не удалось открыть окно ({})", failures.join("; ")))
}

/// winit's `os error at <file>.rs:<line>: <what>` is for its own developers;
/// the user gets `<what>`.
fn without_source_location(msg: &str) -> &str {
    msg.find(".rs:")
        .and_then(|i| msg[i..].find(": ").map(|j| &msg[i + j + 2..]))
        .unwrap_or(msg)
}

fn title() -> String {
    update::app_title()
}

#[cfg(test)]
mod tests {
    use super::without_source_location;

    #[test]
    fn a_winit_error_loses_the_build_machine_path_and_keeps_what_happened() {
        assert_eq!(
            without_source_location(
                "os error at /cargo/registry/src/index.crates.io-1949cf8c6b5b557f/winit-0.30.13/src/platform_impl/linux/mod.rs:788: Failed to open connection to X server"
            ),
            "Failed to open connection to X server"
        );
        assert_eq!(without_source_location("no display"), "no display");
    }
}

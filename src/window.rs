//! The window of one device: the screen in a thin frame with a slim toolbar beside it, like the Android Emulator.
//! Every device window is its own process, so one device never holds up another.

use crate::app::{CARD, INK, LINE, MINT, PANEL, QUIET, RED, style};
use crate::controls::{self, Controls, Request};
use crate::engine::{self, Idle, LAYOUTS, Running};
use crate::screen::{Action, Session};
use crate::store::{Store, capture_file};
use anyhow::{Context, Result, bail};
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Frame, Pos2, Rect, ResizeDirection, RichText, Sense, Stroke, Ui, Vec2,
    ViewportCommand, pos2, vec2,
};
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BEZEL: f32 = 8.0;
const GAP: f32 = 8.0;
/// Longer side of the picture as a part of the height of the monitor: at the start, and at least.
const SHARE: f32 = 0.72;
const LEAST: f32 = 0.55;
const BAR: Vec2 = vec2(44.0, 512.0);
const BUTTON: Vec2 = vec2(34.0, 32.0);
/// Long side of the picture when the window opens.
const LONG: f32 = 760.0;

type Started = Arc<Mutex<Option<Result<Running, String>>>>;

/// What the window shares with the thread that puts the device to sleep.
struct Rest {
    running: Mutex<Option<Running>>,
    used: Mutex<Instant>,
    /// That thread paused the copy.
    paused: AtomicBool,
}

fn watch(rest: &Rest, ctx: &egui::Context) {
    let mut idle = Idle::new();
    loop {
        std::thread::sleep(Idle::EVERY);
        let running = rest.running.lock().unwrap().clone().filter(Running::alive);
        let (Some(r), Ok(store)) = (running, Store::open()) else {
            idle = Idle::new();
            continue;
        };
        let limit = Duration::from_secs(60 * u64::from(store.settings.sleep_after));
        let used = *rest.used.lock().unwrap();
        if limit.is_zero() {
            idle = Idle::new();
        } else if idle.over(&r, used, limit) {
            idle = Idle::new();
            // A failure leaves the device awake, and the next round tries again.
            let slept = engine::sleep(&store, &r).is_ok();
            rest.paused.store(slept && r.is_copy(), Ordering::Relaxed);
            ctx.request_repaint();
        }
    }
}

struct Window {
    name: String,
    store: Store,
    rest: Arc<Rest>,
    /// The device sleeps, and the window waits for a click.
    asleep: bool,
    log: PathBuf,
    runtime: tokio::runtime::Runtime,
    started: Started,
    session: Option<Session>,
    screen: Option<egui::TextureHandle>,
    /// Size of the picture as the window shows it.
    shown: Vec2,
    fitted: bool,
    monitor: Option<Vec2>,
    /// Longer side of the picture as a part of the height of the monitor.
    share: f32,
    /// When Forma itself last changed the size of the window.
    placed: Instant,
    /// Size of the window, and when the user last changed it.
    size: Vec2,
    pulled: Option<Instant>,
    layout: usize,
    controls: Option<Controls>,
    error: Option<String>,
    notice: Option<(String, Instant)>,
    /// The device is saving and stopping; the window closes after that.
    stopping: bool,
    leave: bool,
    /// Since when the device saves and stops, by whatever cause.
    ending: Option<Instant>,
    /// When the log was last read for a stop from outside.
    looked: Instant,
    /// How long that took the last time.
    usual: Duration,
    saves: bool,
    /// Set when the device has stopped, unlike a window that closes and leaves it running.
    stopped: Arc<Mutex<Option<Running>>>,
    /// Held as long as the window is open.
    _lock: File,
}

/// Opens the window of a device and starts the device if it does not run yet.
pub fn run(store: Store, name: &str, options: Vec<String>) -> Result<()> {
    let (device, copy) = engine::split_copy(name);
    store.device(device)?;
    let lock = File::create(lock_file(&store, name))?;
    match lock.try_lock() {
        // Its window is there and waits.
        Err(fs::TryLockError::WouldBlock) if engine::asleep(&store, name) => {
            return engine::awake(&store, name, false).map(drop);
        }
        Err(fs::TryLockError::WouldBlock) => bail!("The window of {name} is already open"),
        other => other.context("Cannot lock the device window")?,
    }
    let shown = picture_size(vec2(LAYOUTS[0].width as f32, LAYOUTS[0].height as f32), LONG, None);
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("{name} - {}", crate::TITLE))
            .with_app_id(crate::APP)
            .with_decorations(false)
            .with_transparent(true)
            .with_inner_size(window_size(shown))
            .with_min_inner_size([240.0, BAR.y])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo/kit/icon-192.png"))?),
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let log = store.log_file(name);
    let saves = copy.is_none() && store.settings.save_state;
    let usual = engine::last_save(&log).unwrap_or(Duration::from_secs(12)) + Duration::from_secs(4);
    let name = name.to_string();
    let stopped = Arc::<Mutex<Option<Running>>>::default();
    let gone = stopped.clone();
    eframe::run_native(
        crate::APP,
        native,
        Box::new(move |cc| {
            style(&cc.egui_ctx);
            let started = Started::default();
            let (slot, ctx, device) = (started.clone(), cc.egui_ctx.clone(), name.clone());
            let rest = Arc::new(Rest {
                running: Mutex::default(),
                used: Mutex::new(Instant::now()),
                paused: AtomicBool::new(false),
            });
            let (resting, watched) = (rest.clone(), cc.egui_ctx.clone());
            std::thread::spawn(move || watch(&resting, &watched));
            let place = store.clone();
            std::thread::spawn(move || {
                let result = engine::start(&store, &device, false, &options).map_err(|e| format!("{e:#}"));
                *slot.lock().unwrap() = Some(result);
                ctx.request_repaint();
            });
            Ok(Box::new(Window {
                name,
                store: place,
                rest,
                asleep: false,
                log,
                runtime,
                started,
                session: None,
                screen: None,
                shown,
                fitted: false,
                monitor: None,
                share: SHARE,
                placed: Instant::now(),
                size: Vec2::ZERO,
                pulled: None,
                layout: 0,
                controls: None,
                error: None,
                notice: None,
                stopping: false,
                leave: false,
                ending: None,
                looked: Instant::now(),
                usual,
                saves,
                stopped,
                _lock: lock,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("The window could not open: {e}"))?;
    // The picture ends a little before the engine does.
    if let Some(r) = gone.lock().unwrap().take() {
        crate::cli::wait_until_gone(&r);
    }
    Ok(())
}

/// Starts `forma -avd` as a process of its own, which outlives this one.
pub fn spawn(name: &str, cold: bool) -> Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["-avd", name]).args(cold.then_some("-cold-boot"));
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    Ok(engine::detach(&mut command).spawn()?)
}

/// Opens the window of a device that runs already, and reports it if that fails at once.
pub fn show(running: &Running) -> Result<()> {
    let mut child = spawn(&running.name, false)?;
    std::thread::sleep(Duration::from_secs(1));
    if child.try_wait()?.is_some() {
        return outcome(child.wait_with_output()?);
    }
    std::thread::spawn(move || child.wait_with_output());
    Ok(())
}

/// What such a process reports at its end.
pub fn outcome(out: Output) -> Result<()> {
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        let line = text.lines().find_map(|l| l.strip_prefix("Error: ")).unwrap_or(text.trim());
        bail!("{line}");
    }
    Ok(())
}

pub fn is_open(store: &Store, name: &str) -> bool {
    let lock = File::open(lock_file(store, name));
    lock.is_ok_and(|f| matches!(f.try_lock_shared(), Err(fs::TryLockError::WouldBlock)))
}

fn lock_file(store: &Store, name: &str) -> PathBuf {
    store.avd_home().join(format!("{name}.window"))
}

/// The picture with `long` as its longer side, smaller if the monitor needs it.
fn picture_size(pixels: Vec2, long: f32, monitor: Option<Vec2>) -> Vec2 {
    let mut scale = long / pixels.max_elem();
    if let Some(m) = monitor.filter(|m| m.min_elem() > 0.0) {
        let room = m * 0.88 - (window_size(Vec2::ZERO) - vec2(0.0, BAR.y - 2.0 * BEZEL));
        scale = scale.min(room.x / pixels.x).min(room.y / pixels.y);
    }
    pixels * scale
}

fn window_size(picture: Vec2) -> Vec2 {
    vec2(picture.x + 2.0 * BEZEL + GAP + BAR.x, (picture.y + 2.0 * BEZEL).max(BAR.y))
}

impl Window {
    fn update(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.started.lock().unwrap().take() {
            match result {
                Ok(r) => {
                    *self.rest.running.lock().unwrap() = Some(r.clone());
                    let session = Session::open(self.runtime.handle(), ctx.clone(), r);
                    if self.stopping {
                        session.send(Action::Stop);
                    }
                    self.session = Some(session);
                }
                Err(_) if engine::GIVE_UP.load(Ordering::Relaxed) => self.leave = true,
                Err(e) => self.error = Some(e),
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.leave {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.stop();
        }
        if let Some(session) = &self.session {
            let mut v = session.view.lock().unwrap();
            self.layout = v.layout;
            let message = v.message.take();
            if v.closed {
                if v.shown {
                    *self.stopped.lock().unwrap() = Some(session.running.clone());
                    self.ending.get_or_insert_with(Instant::now);
                } else {
                    self.error = message;
                }
            } else if let Some(m) = message {
                // A failed stop also reports here, and then closing must be possible again.
                self.stopping = false;
                self.ending = None;
                self.notice = Some((m, Instant::now()));
            }
            let frame = v.frame.take();
            let closed = v.closed;
            drop(v);
            if let Some(image) = frame {
                let before = self.screen.as_ref().map(|t| t.aspect_ratio());
                match &mut self.screen {
                    Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                    None => self.screen = Some(ctx.load_texture("device", image, egui::TextureOptions::LINEAR)),
                }
                let now = self.screen.as_ref().map(|t| t.aspect_ratio());
                // The engine rounds the size of the frames, so a tiny difference is no new shape.
                self.fitted &= before.zip(now).is_some_and(|(a, b)| (a - b).abs() < 0.02);
            }
            if closed {
                self.session = None;
            }
        }
        // On another monitor the window keeps its share of the height.
        let monitor = ctx.input(|i| i.viewport().monitor_size).filter(|m| m.min_elem() > 0.0);
        self.fitted &= self.monitor == monitor;
        self.monitor = monitor;
        if !self.fitted {
            self.fitted = true;
            let pixels = self.screen.as_ref().map_or(self.shown, |t| t.resolution_vec2());
            let height = monitor.map_or(1080.0, |m| m.y);
            let size = |share: f32| window_size(picture_size(pixels, share * height, monitor));
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(size(LEAST)));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size(self.share.max(LEAST))));
            self.placed = Instant::now();
        }
        // A terminal or an AI agent can stop the device too.
        if self.session.is_some() && self.ending.is_none() {
            ctx.request_repaint_after(Duration::from_secs(1));
            if self.looked.elapsed() > Duration::from_secs(1) {
                self.looked = Instant::now();
                self.ending = engine::stop_began(&self.log).then(Instant::now);
            }
        }
        // The window stays until the state is saved, so everybody sees a stop, also one by an AI agent, and a crash.
        if self.ending.is_some() && !self.leave && self.error.is_none() {
            ctx.request_repaint_after(Duration::from_millis(100));
            if self.stopped.lock().unwrap().as_ref().is_some_and(|r| !r.alive()) {
                match engine::check_end(&self.name, &self.log) {
                    Ok(()) if engine::asleep(&self.store, &self.name) && !self.stopping => {
                        self.asleep = true;
                        self.ending = None;
                        *self.stopped.lock().unwrap() = None;
                    }
                    Ok(()) => self.leave = true,
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
            }
        }
        self.rest(ctx);
        if self.leave {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// Notes that the user does something, and wakes the device for it.
    fn rest(&mut self, ctx: &egui::Context) {
        let used = ctx.input(|i| i.pointer.any_down() || i.events.iter().any(|e| matches!(e, egui::Event::Key { .. })));
        if used {
            *self.rest.used.lock().unwrap() = Instant::now();
        }
        if self.asleep {
            ctx.request_repaint_after(Duration::from_secs(1));
            // An AI agent can wake it too.
            if !self.leave && (used || !engine::asleep(&self.store, &self.name)) {
                self.asleep = false;
                let (slot, ctx) = (self.started.clone(), ctx.clone());
                let (store, name) = (self.store.clone(), self.name.clone());
                std::thread::spawn(move || {
                    let result = engine::awake(&store, &name, false).map_err(|e| format!("{e:#}"));
                    *slot.lock().unwrap() = Some(result);
                    ctx.request_repaint();
                });
            }
        } else if used
            && self.rest.paused.swap(false, Ordering::Relaxed)
            && let Some(r) = self.rest.running.lock().unwrap().clone()
        {
            std::thread::spawn(move || engine::wake(&r));
        }
    }

    /// Stops the device; the window closes when the engine is gone.
    fn stop(&mut self) {
        // An engine that hangs must not hold the window forever.
        let stuck = self.ending.is_some_and(|t| t.elapsed() > Duration::from_secs(60));
        if self.error.is_some() || self.asleep || stuck {
            self.leave = true;
        }
        if self.stopping || self.ending.is_some() {
            return;
        }
        self.stopping = true;
        self.ending = Some(Instant::now());
        match &self.session {
            Some(s) if !s.send(Action::Stop) => self.leave = true,
            Some(_) => {}
            None => engine::GIVE_UP.store(true, Ordering::Relaxed),
        }
    }

    fn send(&self, action: Action) {
        if let Some(s) = &self.session {
            s.send(action);
        }
    }

    /// Starts or finishes a recording away from the window; the result arrives as a message.
    fn record(&self, ctx: &egui::Context) {
        let Some(session) = &self.session else { return };
        let (running, view, ctx) = (session.running.clone(), session.view.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = if running.recording() {
                running.finish_recording().map(|file| file.map(|f| format!("Saved {}", f.display())))
            } else {
                running.record(&capture_file(&running.name, "webm")).map(|()| Some("Recording".into()))
            };
            view.lock().unwrap().message = result.unwrap_or_else(|e| Some(format!("{e:#}")));
            ctx.request_repaint();
        });
    }

    fn device(&mut self, ui: &mut Ui, body: Rect) {
        ui.painter().rect_filled(body, 18, Color32::BLACK);
        ui.painter().rect_stroke(body, 18, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
        let rect = body.shrink(BEZEL);
        let booted = self.session.as_ref().is_some_and(|s| s.view.lock().unwrap().booted);
        if let (Some(session), Some(texture)) = (&self.session, &self.screen) {
            let picture =
                egui::Image::new((texture.id(), rect.size())).corner_radius(10).sense(Sense::click_and_drag());
            let r = ui.put(rect, picture);
            if ui.memory(|m| m.focused().is_none()) {
                r.request_focus();
            }
            touch(session, ui, &r, rect);
            keyboard(session, ui, &r);
        }
        let state = match (&self.error, &self.notice) {
            (Some(e), _) => Some((e.clone(), RED, false)),
            _ if self.ending.is_some() => {
                let what = if self.saves { "Saving the state" } else { "Stopping" };
                let outside = "Stopped from a terminal or by an AI agent.\n";
                Some((format!("{}{what}", if self.stopping { "" } else { outside }), QUIET, true))
            }
            _ if self.asleep || self.rest.paused.load(Ordering::Relaxed) => {
                Some(("Asleep. Click to continue".into(), QUIET, false))
            }
            (_, Some((text, _))) => Some((text.clone(), QUIET, false)),
            _ if !booted => Some(("Android is starting".into(), QUIET, true)),
            _ => None,
        };
        if let Some((text, color, busy)) = state {
            let place = rect.center_bottom() - vec2(0.0, 10.0);
            let area = egui::Area::new(ui.scope_id().with("state")).fixed_pos(place).pivot(egui::Align2::CENTER_BOTTOM);
            area.interactable(false).show(ui.ctx(), |ui| {
                ui.set_max_width(rect.width() - 20.0);
                Frame::new().fill(CARD).corner_radius(10).inner_margin(10).show(ui, |ui| {
                    if let (Some(since), true) = (self.ending, busy) {
                        ui.label(RichText::new(text).color(color));
                        // The engine reports no progress, so the last time is the measure.
                        let part = (since.elapsed().as_secs_f32() / self.usual.as_secs_f32()).min(0.95);
                        ui.add(egui::ProgressBar::new(part).fill(MINT).desired_height(6.0));
                    } else if busy {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(text).color(color));
                        });
                    } else {
                        ui.label(RichText::new(text).color(color));
                    }
                });
            });
        }
        if let Some((_, since)) = &self.notice {
            match Duration::from_secs(5).checked_sub(since.elapsed()) {
                Some(left) => ui.ctx().request_repaint_after(left),
                None => self.notice = None,
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, rect: Rect) {
        ui.painter().rect_filled(rect, 12, PANEL);
        ui.painter().rect_stroke(rect, 12, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(5.0)));
        let ui = &mut ui;
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let line = |ui: &mut Ui| {
            let (r, _) = ui.allocate_exact_size(vec2(BUTTON.x, 7.0), Sense::hover());
            ui.painter().hline(r.x_range().shrink(6.0), r.center().y, Stroke::new(1.0, LINE));
        };
        // Free space to grab; the press reaches the frame below, which moves the window.
        let (grip, _) = ui.allocate_exact_size(vec2(BUTTON.x, 24.0), Sense::hover());
        for (x, y) in (0..3).flat_map(|x| [(x, 0), (x, 1)]) {
            let at = grip.center() + vec2(x as f32 * 6.0 - 6.0, y as f32 * 6.0 - 3.0);
            ui.painter().circle_filled(at, 1.4, QUIET);
        }
        if ui.rect_contains_pointer(grip) {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        if tool(ui, Icon::Close, "Close: stop the device").clicked() {
            self.stop();
        }
        if tool(ui, Icon::Minimize, "Minimize").clicked() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        line(ui);
        for (icon, name, key) in [
            (Icon::Power, "Power", "Power"),
            (Icon::VolumeUp, "Volume up", "AudioVolumeUp"),
            (Icon::VolumeDown, "Volume down", "AudioVolumeDown"),
        ] {
            if tool(ui, icon, name).clicked() {
                self.send(Action::Key(key));
            }
        }
        for (icon, name, turn) in [(Icon::Left, "Rotate left", 1), (Icon::Right, "Rotate right", -1)] {
            if tool(ui, icon, name).clicked() {
                self.send(Action::Rotate(turn));
            }
        }
        line(ui);
        if tool(ui, Icon::Camera, "Take screenshot").clicked() {
            self.send(Action::Screenshot(capture_file(&self.name, "png")));
        }
        let recording = self.session.as_ref().is_some_and(|s| s.running.recording());
        let (icon, name) = if recording { (Icon::Finish, "Finish recording") } else { (Icon::Record, "Record video") };
        if tool(ui, icon, name).clicked() {
            self.record(ui.ctx());
        }
        let r = tool(ui, Icon::Layout, "Layout");
        egui::Popup::menu(&r).show(|ui| {
            for (i, l) in LAYOUTS.iter().enumerate() {
                if ui.selectable_label(i == self.layout, l.name).clicked() && i != self.layout {
                    self.send(Action::Layout(i));
                }
            }
        });
        line(ui);
        for (icon, name, key) in [
            (Icon::Back, "Back", "GoBack"),
            (Icon::Home, "Home", "GoHome"),
            (Icon::Recents, "Recent apps", "AppSwitch"),
        ] {
            if tool(ui, icon, name).clicked() {
                self.send(Action::Key(key));
            }
        }
        line(ui);
        let r = tool(ui, Icon::More, "More");
        egui::Popup::menu(&r).show(|ui| {
            if let Some(s) = &self.session {
                ui.label(RichText::new(format!("{} · {}", self.name, s.running.serial)).color(QUIET).small());
            }
            if let Some(s) = &self.session {
                for (name, hint, page) in [
                    ("Extended controls", "Calls, messages, battery, sensors and more", 0),
                    ("Files and apps", "Install an APK, copy files to and from the device", controls::FILES),
                    ("Log", "What Android and the apps write, with a filter", controls::LOG),
                ] {
                    if ui.button(name).on_hover_text(hint).clicked() {
                        self.controls = Some(Controls::new(ui.ctx(), s.running.clone(), page));
                    }
                }
            }
            if ui.button("Devices and settings").clicked()
                && let Err(e) = open_manager()
            {
                self.notice = Some((format!("{e:#}"), Instant::now()));
            }
            if ui.button("Close window, keep running").clicked() {
                self.leave = true;
            }
            ui.label(
                RichText::new("Drop an APK on the screen to install it, or another file to copy it")
                    .color(QUIET)
                    .small(),
            );
        });
    }

    /// While the user pulls at an edge: a border around the device and its new size.
    fn outline(&mut self, ui: &mut Ui, all: Rect, body: Rect) {
        const STAY: Duration = Duration::from_millis(800);
        if (all.size() - self.size).abs().max_elem() > 0.5 {
            self.size = all.size();
            // The desktop answers a change by Forma a moment later.
            self.pulled = (self.placed.elapsed() > Duration::from_secs(1)).then(Instant::now);
        }
        let Some(since) = self.pulled else { return };
        let Some(left) = STAY.checked_sub(since.elapsed()) else {
            // The phone keeps its shape, so the window can be larger than it. That rest would swallow clicks.
            self.pulled = None;
            self.share = self.shown.max_elem() / self.monitor.map_or(1080.0, |m| m.y);
            self.fitted = false;
            ui.ctx().request_repaint();
            return;
        };
        ui.ctx().request_repaint_after(left);
        let painter =
            ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("outline")));
        let r = body.shrink(1.0);
        let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
        painter.extend(egui::Shape::dashed_line(&corners, Stroke::new(2.0, MINT), 8.0, 5.0));
        let device = &LAYOUTS[self.layout];
        let part = self.shown.max_elem() * ui.ctx().pixels_per_point() / device.width.max(device.height) as f32;
        let text = format!("{:.0} × {:.0}  ·  {:.0} %", self.shown.x, self.shown.y, part * 100.0);
        let text = painter.layout_no_wrap(text, egui::FontId::proportional(16.0), Color32::WHITE);
        let place = Rect::from_center_size(body.center(), text.size() + vec2(24.0, 14.0));
        painter.rect_filled(place, 10, CARD);
        painter.galley(place.min + vec2(12.0, 7.0), text, Color32::WHITE);
    }

    fn extended(&mut self, ctx: &egui::Context) {
        let Some(session) = self.session.as_ref().filter(|_| self.ending.is_none()) else {
            self.controls = None;
            return;
        };
        let Some(controls) = &mut self.controls else { return };
        if let Some(text) = session.view.lock().unwrap().clipboard.take() {
            controls.clipboard = text;
        }
        let (open, request) = controls.show(ctx);
        match request {
            Request::None => {}
            Request::Pose(degrees) => self.send(Action::Pose(degrees)),
            Request::Copy(text) => self.send(Action::Copy(text)),
            Request::Paste => self.send(Action::Paste),
        }
        if !open {
            self.controls = None;
        }
    }

    fn take_dropped(&mut self, ctx: &egui::Context) {
        let Some(session) = &self.session else { return };
        for file in ctx.input(|i| i.raw.dropped_files.clone()) {
            let path = file.path().to_path_buf();
            let app = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk"));
            let what = if app { "Installing" } else { "Copying" };
            self.notice = Some((format!("{what} {}", path.display()), Instant::now()));
            let (running, view, ctx) = (session.running.clone(), session.view.clone(), ctx.clone());
            std::thread::spawn(move || {
                let result = if app {
                    engine::install(&running, &path).map(|()| "The app is installed".into())
                } else {
                    engine::push(&running, &path).map(|()| format!("Copied to {}", engine::INBOX))
                };
                view.lock().unwrap().message = Some(result.unwrap_or_else(|e| format!("{e:#}")));
                ctx.request_repaint();
            });
        }
    }
}

impl eframe::App for Window {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update(&ctx);
        let all = ctx.content_rect();
        frame_controls(ui, all);
        let room = all.size() - vec2(2.0 * BEZEL + GAP + BAR.x, 2.0 * BEZEL);
        let pixels = self.screen.as_ref().map_or(self.shown, |t| t.resolution_vec2());
        self.shown = pixels * (room.x / pixels.x).min(room.y / pixels.y).max(0.01);
        let width = self.shown.x + 2.0 * BEZEL + GAP + BAR.x;
        let start = pos2(all.center().x - width / 2.0, all.top());
        let body = Rect::from_min_size(start, self.shown + Vec2::splat(2.0 * BEZEL));
        self.device(ui, body);
        self.toolbar(ui, Rect::from_min_size(pos2(body.right() + GAP, all.top()), BAR));
        self.outline(ui, all, body);
        self.take_dropped(&ctx);
        self.extended(&ctx);
    }
}

/// Without a title bar the window itself moves with the frame and resizes at its edges.
fn frame_controls(ui: &mut Ui, all: Rect) {
    const EDGE: f32 = 5.0;
    let r = ui.interact(all, ui.scope_id().with("move"), Sense::click_and_drag());
    let Some(p) = r.interact_pointer_pos().or(r.hover_pos()) else { return };
    let (w, e) = (p.x < all.left() + EDGE, p.x > all.right() - EDGE);
    let (n, s) = (p.y < all.top() + EDGE, p.y > all.bottom() - EDGE);
    let edge = match (n, s, w, e) {
        (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest)),
        (true, _, _, true) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast)),
        (_, true, true, _) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest)),
        (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast)),
        (true, ..) => Some((ResizeDirection::North, CursorIcon::ResizeNorth)),
        (_, true, ..) => Some((ResizeDirection::South, CursorIcon::ResizeSouth)),
        (_, _, true, _) => Some((ResizeDirection::West, CursorIcon::ResizeWest)),
        (_, _, _, true) => Some((ResizeDirection::East, CursorIcon::ResizeEast)),
        _ => None,
    };
    if let Some((_, cursor)) = edge {
        ui.ctx().set_cursor_icon(cursor);
    }
    match edge {
        Some((d, _)) if r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) => {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(d));
        }
        // Not at the press: the desktop then takes the mouse, and a button would never see its release.
        None if r.drag_started() => ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag),
        _ => {}
    }
}

fn open_manager() -> Result<()> {
    let mut child = engine::detach(Command::new(std::env::current_exe()?).arg("app")).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[derive(Clone, Copy)]
enum Icon {
    Close,
    Minimize,
    Power,
    VolumeUp,
    VolumeDown,
    Left,
    Right,
    Camera,
    Record,
    Finish,
    Layout,
    Back,
    Home,
    Recents,
    More,
}

fn tool(ui: &mut Ui, icon: Icon, name: &str) -> egui::Response {
    // Takes drags as well, or they would go to the frame below and move the window.
    let (rect, r) = ui.allocate_exact_size(BUTTON, Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let red = matches!(icon, Icon::Close) && r.hovered();
    let (fill, color) = match (r.is_pointer_button_down_on(), r.hovered() || r.has_focus()) {
        (true, _) => (MINT, INK),
        (_, true) => (if red { RED } else { LINE }, if red { INK } else { Color32::WHITE }),
        _ if matches!(icon, Icon::Finish) => (Color32::TRANSPARENT, RED),
        _ => (Color32::TRANSPARENT, QUIET),
    };
    ui.painter().rect_filled(rect.shrink(1.0), CornerRadius::same(7), fill);
    draw(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(18.0)), icon, color);
    r.on_hover_text(name)
}

/// Draws on a grid of 24 by 24, so all icons share one line width.
fn draw(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let unit = rect.width() / 24.0;
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * unit;
    let stroke = Stroke::new(1.6, color);
    let line = |points: &[(f32, f32)]| {
        painter.line(points.iter().map(|&(x, y)| at(x, y)).collect(), stroke);
    };
    // Angles in degrees, clockwise from the right.
    let arc = |x: f32, y: f32, radius: f32, from: f32, to: f32| {
        let points = (0..=20).map(|i| {
            let a = (from + (to - from) * i as f32 / 20.0).to_radians();
            at(x + radius * a.cos(), y + radius * a.sin())
        });
        painter.line(points.collect(), stroke);
    };
    let square = |x: f32, y: f32, w: f32, h: f32| {
        let r = Rect::from_min_max(at(x, y), at(x + w, y + h));
        painter.rect_stroke(r, 2, stroke, egui::StrokeKind::Middle);
    };
    match icon {
        Icon::Close => {
            line(&[(5.0, 5.0), (19.0, 19.0)]);
            line(&[(19.0, 5.0), (5.0, 19.0)]);
        }
        Icon::Minimize => line(&[(5.0, 17.0), (19.0, 17.0)]),
        Icon::Power => {
            arc(12.0, 13.0, 8.0, -50.0, 230.0);
            line(&[(12.0, 3.0), (12.0, 12.0)]);
        }
        Icon::VolumeUp | Icon::VolumeDown => {
            line(&[(3.0, 9.0), (7.0, 9.0), (12.0, 4.5), (12.0, 19.5), (7.0, 15.0), (3.0, 15.0), (3.0, 9.0)]);
            arc(12.0, 12.0, 4.5, -45.0, 45.0);
            if matches!(icon, Icon::VolumeUp) {
                arc(12.0, 12.0, 9.0, -45.0, 45.0);
            }
        }
        Icon::Left => {
            arc(12.0, 12.0, 8.0, -150.0, 130.0);
            line(&[(4.5, 3.0), (5.0, 8.3), (10.3, 8.0)]);
        }
        Icon::Right => {
            arc(12.0, 12.0, 8.0, -30.0, -310.0);
            line(&[(19.5, 3.0), (19.0, 8.3), (13.7, 8.0)]);
        }
        Icon::Camera => {
            square(2.5, 7.0, 19.0, 13.0);
            line(&[(8.0, 7.0), (9.5, 4.0), (14.5, 4.0), (16.0, 7.0)]);
            painter.circle_stroke(at(12.0, 13.5), 3.5 * unit, stroke);
        }
        Icon::Record | Icon::Finish => {
            painter.circle_stroke(at(12.0, 12.0), 9.0 * unit, stroke);
            if matches!(icon, Icon::Record) {
                painter.circle_filled(at(12.0, 12.0), 4.5 * unit, color);
            } else {
                painter.rect_filled(Rect::from_min_max(at(8.0, 8.0), at(16.0, 16.0)), 1, color);
            }
        }
        Icon::Layout => {
            square(2.5, 4.0, 19.0, 14.0);
            square(13.5, 9.0, 8.0, 12.0);
        }
        Icon::Back => line(&[(17.5, 4.0), (5.5, 12.0), (17.5, 20.0), (17.5, 4.0)]),
        Icon::Home => {
            painter.circle_stroke(at(12.0, 12.0), 8.0 * unit, stroke);
        }
        Icon::Recents => square(5.0, 5.0, 14.0, 14.0),
        Icon::More => {
            for x in [5.0, 12.0, 19.0] {
                painter.circle_filled(at(x, 12.0), 1.8 * unit, color);
            }
        }
    }
}

fn touch(session: &Session, ui: &Ui, r: &egui::Response, rect: Rect) {
    let place = |p: Pos2| pos2((p.x - rect.left()) / rect.width(), (p.y - rect.top()) / rect.height());
    if r.is_pointer_button_down_on() {
        r.request_focus();
        let (moved, pressed) = ui.input(|i| (i.pointer.delta() != Vec2::ZERO, i.pointer.any_pressed()));
        if let Some(p) = r.interact_pointer_pos().filter(|_| moved || pressed) {
            session.send(Action::Touch { at: place(p), down: true });
        }
    } else if r.clicked() || r.drag_stopped() {
        r.request_focus();
        if let Some(p) = r.interact_pointer_pos() {
            session.send(Action::Touch { at: place(p), down: false });
        }
    }
}

fn keyboard(session: &Session, ui: &Ui, r: &egui::Response) {
    if !r.has_focus() {
        return;
    }
    // Tab, arrows and Escape belong to the device while it has the focus.
    let filter = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
    ui.memory_mut(|m| m.set_focus_lock_filter(r.id, filter));
    for event in ui.input(|i| i.events.clone()) {
        match event {
            egui::Event::Text(t) | egui::Event::Paste(t) => {
                session.send(Action::Text(t));
            }
            egui::Event::Key { key, pressed: true, .. } => {
                let name = match key {
                    egui::Key::Enter => "Enter",
                    egui::Key::Backspace => "Backspace",
                    egui::Key::Delete => "Delete",
                    egui::Key::Tab => "Tab",
                    egui::Key::Escape => "GoBack",
                    egui::Key::ArrowLeft => "ArrowLeft",
                    egui::Key::ArrowRight => "ArrowRight",
                    egui::Key::ArrowUp => "ArrowUp",
                    egui::Key::ArrowDown => "ArrowDown",
                    _ => continue,
                };
                session.send(Action::Key(name));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_fits_the_picture_and_the_monitor() {
        let phone = vec2(1080.0, 2400.0);
        assert_eq!(picture_size(phone, 760.0, None), vec2(342.0, 760.0));
        let turned = window_size(picture_size(phone.yx(), 760.0, None));
        assert_eq!(turned, vec2(828.0, BAR.y), "a flat picture still leaves room for the toolbar");
        let small = window_size(picture_size(phone, 760.0, Some(vec2(1280.0, 720.0))));
        assert!(small.y <= 720.0 * 0.88 + 0.1 && small.y > 600.0, "{small}");
    }
}

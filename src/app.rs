//! The Forma window. Disk and network work runs on other threads, so the window always answers.

use crate::catalog::{Catalog, Package};
use crate::download::{self, Job, Jobs, Phase, human};
use crate::engine::{self, LAYOUTS, Running};
use crate::screen::{Action, Session};
use crate::store::{Device, Store};
use anyhow::Result;
use eframe::egui::{self, Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, Ui};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MINT: Color32 = Color32::from_rgb(0x5B, 0xE7, 0xA9);
const INK: Color32 = Color32::from_rgb(0x0E, 0x1F, 0x19);
const PANEL: Color32 = Color32::from_rgb(0x12, 0x17, 0x15);
const PAGE: Color32 = Color32::from_rgb(0x18, 0x1E, 0x1B);
const CARD: Color32 = Color32::from_rgb(0x21, 0x29, 0x25);
const LINE: Color32 = Color32::from_rgb(0x33, 0x3E, 0x39);
const QUIET: Color32 = Color32::from_rgb(0x9D, 0xAD, 0xA6);
const RED: Color32 = Color32::from_rgb(0xFF, 0x8A, 0x80);

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Versions,
    Devices,
    Settings,
}

/// What is on disk, read once a second away from the window.
#[derive(Clone, Default)]
struct Disk {
    installed: HashSet<String>,
    devices: Vec<Device>,
    running: Vec<Running>,
    delete_requests: Vec<String>,
    free: Option<u64>,
}

#[derive(Default)]
struct Shared {
    catalog: Mutex<Option<Result<Arc<Catalog>, String>>>,
    disk: Mutex<Disk>,
    message: Mutex<Option<String>>,
    /// Devices whose engine is on its way up.
    starting: Mutex<HashSet<String>>,
}

enum Dialog {
    Licence { image: String, id: String, text: String },
    Create { image: Package, name: String },
    Delete { name: String },
}

pub struct App {
    ctx: egui::Context,
    store: Arc<Mutex<Store>>,
    shared: Arc<Shared>,
    jobs: Jobs,
    page: Page,
    runtime: tokio::runtime::Runtime,
    session: Option<Session>,
    screen: Option<egui::TextureHandle>,
    show_all: bool,
    dialog: Option<Dialog>,
    logo: egui::TextureHandle,
    images_dir: String,
    devices_dir: String,
}

pub fn run() -> Result<()> {
    let store = Store::open()?;
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo/kit/icon-192.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Forma")
            .with_app_id("forma")
            .with_inner_size([1080.0, 760.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("forma", options, Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, store)?))))
        .map_err(|e| anyhow::anyhow!("The window could not open: {e}"))
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = [10.0, 8.0].into();
        s.spacing.button_padding = [14.0, 7.0].into();
        for (kind, size) in [
            (egui::TextStyle::Heading, 24.0),
            (egui::TextStyle::Body, 15.0),
            (egui::TextStyle::Button, 15.0),
            (egui::TextStyle::Small, 12.5),
        ] {
            s.text_styles.insert(kind, egui::FontId::proportional(size));
        }
        let v = &mut s.visuals;
        v.panel_fill = PAGE;
        v.window_fill = CARD;
        v.extreme_bg_color = PANEL;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.selection.bg_fill = Color32::from_rgb(0x1D, 0x5B, 0x43);
        v.selection.stroke = Stroke::new(1.0, MINT);
        v.hyperlink_color = MINT;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = CornerRadius::same(8);
        }
        v.widgets.inactive.weak_bg_fill = LINE;
        v.widgets.noninteractive.fg_stroke.color = Color32::from_rgb(0xE6, 0xEE, 0xEA);
        v.widgets.inactive.fg_stroke.color = Color32::from_rgb(0xE6, 0xEE, 0xEA);
    });
}

fn primary(text: impl Into<String>) -> Button<'static> {
    Button::new(RichText::new(text).color(INK).strong()).fill(MINT)
}

fn quiet(text: impl Into<String>) -> RichText {
    RichText::new(text).color(QUIET)
}

fn card<R>(ui: &mut Ui, highlight: bool, content: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, if highlight { MINT } else { LINE }))
        .corner_radius(12)
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui)
        })
        .inner
}

impl App {
    fn new(ctx: &egui::Context, store: Store) -> std::io::Result<Self> {
        style(ctx);
        let png = eframe::icon_data::from_png_bytes(include_bytes!(
            "../assets/logo/kit/forma-horizontal-mono-5be7a9-1200.png"
        ))
        .expect("the logo is part of the program");
        let image = egui::ColorImage::from_rgba_unmultiplied([png.width as usize, png.height as usize], &png.rgba);
        let app = Self {
            ctx: ctx.clone(),
            images_dir: store.settings.images_dir.display().to_string(),
            devices_dir: store.settings.devices_dir.display().to_string(),
            store: Arc::new(Mutex::new(store)),
            shared: Arc::default(),
            jobs: Jobs::default(),
            page: Page::Versions,
            runtime: tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?,
            session: None,
            screen: None,
            show_all: false,
            dialog: None,
            logo: ctx.load_texture(
                "logo",
                image,
                egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)),
            ),
        };
        app.load_catalog();
        app.watch_disk();
        Ok(app)
    }

    fn load_catalog(&self) {
        *self.shared.catalog.lock().unwrap() = None;
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let result = Catalog::fetch().map(Arc::new).map_err(|e| format!("{e:#}"));
            *shared.catalog.lock().unwrap() = Some(result);
            ctx.request_repaint();
        });
    }

    fn watch_disk(&self) {
        let (shared, store, ctx) = (self.shared.clone(), self.store.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            loop {
                let store = store.lock().unwrap().clone();
                let devices = store.devices();
                let mut ids = vec!["emulator".to_string()];
                if let Some(Ok(c)) = &*shared.catalog.lock().unwrap() {
                    ids.extend(c.images.iter().map(|i| i.id.clone()));
                }
                ids.retain(|id| store.installed_revision(id).is_some());
                let disk = Disk {
                    installed: ids.into_iter().collect(),
                    delete_requests: devices
                        .iter()
                        .filter(|d| store.delete_requested(&d.name))
                        .map(|d| d.name.clone())
                        .collect(),
                    running: engine::running(&devices),
                    devices,
                    free: fs4::available_space(&store.settings.images_dir).ok(),
                };
                *shared.disk.lock().unwrap() = disk;
                ctx.request_repaint();
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    /// Runs `work` away from the window and shows its error, if any.
    fn background(&self, work: impl FnOnce(&Store) -> Result<()> + Send + 'static) {
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        let store = self.store.lock().unwrap().clone();
        std::thread::spawn(move || {
            if let Err(e) = work(&store) {
                *shared.message.lock().unwrap() = Some(format!("{e:#}"));
            }
            ctx.request_repaint();
        });
    }

    fn start(&self, name: &str) {
        let (name, shared) = (name.to_string(), self.shared.clone());
        shared.starting.lock().unwrap().insert(name.clone());
        self.background(move |s| {
            let result = engine::start(s, &name);
            if let Ok(r) = &result {
                let mut disk = shared.disk.lock().unwrap();
                if !disk.running.contains(r) {
                    disk.running.push(r.clone());
                }
            }
            shared.starting.lock().unwrap().remove(&name);
            result.map(drop)
        });
    }

    /// The live screen of one device with its controls.
    fn device(&mut self, ui: &mut Ui) {
        let Some(session) = &self.session else { return };
        let (frame, layout, booted, closed) = {
            let mut v = session.view.lock().unwrap();
            if let Some(m) = v.message.take() {
                *self.shared.message.lock().unwrap() = Some(m);
            }
            (v.frame.take(), v.layout, v.booted, v.closed)
        };
        if closed {
            self.session = None;
            self.screen = None;
            return;
        }
        if let Some(image) = frame {
            match &mut self.screen {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => self.screen = Some(ui.ctx().load_texture("device", image, egui::TextureOptions::LINEAR)),
            }
        }
        let mut close = false;
        ui.horizontal(|ui| {
            close = ui.button("Back to devices").clicked();
            ui.label(RichText::new(&session.running.name).size(17.0).strong());
            ui.label(quiet(&session.running.serial));
            if !booted {
                ui.spinner();
                ui.label(quiet("Android is starting"));
            }
        });
        egui::Panel::right("controls").exact_size(150.0).resizable(false).show_separator_line(false).show(ui, |ui| {
            let wide = |ui: &mut Ui, text: RichText, on: bool| {
                let b = Button::new(text).fill(if on { MINT } else { LINE });
                ui.add_sized([ui.available_width(), 32.0], b).clicked()
            };
            ui.label(quiet("Layout"));
            for (i, name) in LAYOUTS.iter().map(|l| l.name).enumerate() {
                let on = i == layout;
                let text = if on { RichText::new(name).color(INK).strong() } else { RichText::new(name) };
                if wide(ui, text, on) && !on {
                    session.send(Action::Layout(i));
                }
            }
            if wide(ui, "Rotate".into(), false) {
                session.send(Action::Rotate);
            }
            ui.add_space(8.0);
            ui.label(quiet("Buttons"));
            for (name, key) in [
                ("Back", "GoBack"),
                ("Home", "GoHome"),
                ("Recents", "AppSwitch"),
                ("Volume up", "AudioVolumeUp"),
                ("Volume down", "AudioVolumeDown"),
                ("Power", "Power"),
            ] {
                if wide(ui, name.into(), false) {
                    session.send(Action::Key(key));
                }
            }
            ui.add_space(8.0);
            if wide(ui, "Screenshot".into(), false) {
                let folder = directories::UserDirs::new()
                    .and_then(|d| d.picture_dir().map(|p| p.to_path_buf()))
                    .unwrap_or_else(std::env::temp_dir);
                let seconds = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
                session.send(Action::Screenshot(folder.join(format!("{}-{seconds}.png", session.running.name))));
            }
            if wide(ui, RichText::new("Stop device").color(RED), false) {
                session.send(Action::Stop);
                self.shared.message.lock().unwrap().replace("Saving and stopping the device".into());
            }
        });
        egui::CentralPanel::default().frame(Frame::new().inner_margin(Margin::symmetric(0, 8))).show(ui, |ui| {
            let Some(texture) = &self.screen else {
                ui.centered_and_justified(|ui| ui.spinner());
                return;
            };
            let (space, size) = (ui.available_size(), texture.resolution_vec2());
            let size = size * (space.x / size.x).min(space.y / size.y);
            ui.centered_and_justified(|ui| {
                let picture = egui::Image::new((texture.id(), size)).corner_radius(10).sense(Sense::click_and_drag());
                let r = ui.add(picture);
                let rect = egui::Rect::from_center_size(r.rect.center(), size);
                touch(session, ui, &r, rect);
                keyboard(session, ui, &r);
            });
        });
        for file in ui.input(|i| i.raw.dropped_files.clone()) {
            let path = file.path().to_path_buf();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk")) {
                self.say(format!("Installing {}", path.display()));
                let (running, shared) = (session.running.clone(), self.shared.clone());
                self.background(move |_| {
                    engine::adb(&running, &["install", "-r", &path.to_string_lossy()])?;
                    *shared.message.lock().unwrap() = Some("The app is installed".into());
                    Ok(())
                });
            }
        }
        if close {
            self.session = None;
            self.screen = None;
        }
    }

    fn say(&self, text: impl Into<String>) {
        *self.shared.message.lock().unwrap() = Some(text.into());
    }

    /// Starts a download, or first asks for a licence that is not accepted yet.
    fn download(&mut self, catalog: &Catalog, id: &str) {
        let store = self.store.lock().unwrap().clone();
        let needed = match download::needed(&store, catalog, id) {
            Ok(n) => n,
            Err(e) => return self.say(format!("{e:#}")),
        };
        for p in needed {
            let text = catalog.licences.get(&p.licence).cloned().unwrap_or_default();
            if !store.accepted(&p.licence, &text) {
                self.dialog = Some(Dialog::Licence { image: id.into(), id: p.licence, text });
                return;
            }
        }
        if let Err(e) = self.jobs.start(&store, catalog, id) {
            self.say(format!("{e:#}"));
        }
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        let size = self.logo.resolution_vec2();
        ui.image((self.logo.id(), size * (150.0 / size.x)));
        ui.add_space(18.0);
        for (page, name) in
            [(Page::Versions, "Android versions"), (Page::Devices, "Devices"), (Page::Settings, "Settings")]
        {
            let on = self.page == page;
            let text = RichText::new(name).color(if on { MINT } else { QUIET });
            let button = Button::new(text)
                .fill(if on { INK } else { Color32::TRANSPARENT })
                .min_size([ui.available_width(), 36.0].into());
            if ui.add(button).clicked() {
                self.page = page;
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if let Some(free) = self.shared.disk.lock().unwrap().free {
                ui.label(quiet(format!("{} free for images", human(free))).small());
            }
        });
    }

    fn versions(&mut self, ui: &mut Ui) {
        ui.heading("Android versions");
        let state = self.shared.catalog.lock().unwrap().clone();
        let catalog = match state {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(quiet("Reading Google's list"));
                });
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(RED, e);
                if ui.button("Try again").clicked() {
                    self.load_catalog();
                }
                return;
            }
            Some(Ok(c)) => c,
        };
        ui.label(quiet("Downloaded straight from Google. The emulator engine comes along the first time."));
        ui.add_space(6.0);
        let best = catalog.recommended().cloned();
        if let Some(p) = &best {
            self.image_card(ui, &catalog, p, true);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Other versions").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.checkbox(&mut self.show_all, "Show beta and special builds");
            });
        });
        for p in &catalog.images {
            if Some(&p.id) != best.as_ref().map(|b| &b.id) && (self.show_all || !p.special) {
                self.image_card(ui, &catalog, p, false);
            }
        }
    }

    fn image_card(&mut self, ui: &mut Ui, catalog: &Catalog, p: &Package, best: bool) {
        let installed = self.shared.disk.lock().unwrap().installed.contains(&p.id);
        let job = self.jobs.get(&p.id);
        let running = job.as_ref().is_some_and(|j| j.result.lock().unwrap().is_none());
        card(ui, best, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    if best {
                        ui.label(RichText::new("Recommended for you").color(MINT).small());
                    }
                    ui.label(RichText::new(p.title()).size(if best { 22.0 } else { 17.0 }).strong());
                    ui.label(quiet(format!("{} · revision {}", p.detail(), crate::catalog::dotted(&p.revision))));
                    if best {
                        ui.label(quiet("The newest finished Android with the Play Store that the engine can run."));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if installed {
                        if ui.add(primary("Create device")).clicked() {
                            self.dialog = Some(Dialog::Create { image: p.clone(), name: format!("android-{}", p.api) });
                        }
                        ui.label(RichText::new("Installed").color(MINT));
                    } else if running {
                        let job = job.as_ref().expect("a running job exists");
                        if job.control.snapshot().phase == Phase::Downloading && ui.button("Pause").clicked() {
                            job.control.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    } else {
                        let label = if job.is_some() { "Resume".into() } else { format!("Download {}", human(p.size)) };
                        let button = if best { primary(label) } else { Button::new(label) };
                        if ui.add(button).clicked() {
                            self.download(catalog, &p.id);
                        }
                    }
                });
            });
            if let Some(job) = job.filter(|_| !installed) {
                progress(ui, &job);
            }
        });
    }

    fn devices(&mut self, ui: &mut Ui) {
        ui.heading("Devices");
        ui.label(quiet("Running devices keep running when this window closes."));
        let disk = self.shared.disk.lock().unwrap().clone();
        if disk.devices.is_empty() {
            ui.label(quiet("No device yet. Download an Android version, then create a device from it."));
            if ui.add(primary("Choose a version")).clicked() {
                self.page = Page::Versions;
            }
        }
        for d in &disk.devices {
            card(ui, false, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&d.name).size(17.0).strong());
                        ui.label(quiet(d.image.split(';').nth(1).unwrap_or_default().replace("android-", "API ")));
                        ui.label(quiet(d.dir.display().to_string()).small());
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(r) = disk.running.iter().find(|r| r.name == d.name) {
                            if ui.add(primary("Open")).clicked() {
                                self.screen = None;
                                self.session = Some(Session::open(self.runtime.handle(), self.ctx.clone(), r.clone()));
                            }
                            ui.label(RichText::new(format!("Running · {}", r.serial)).color(MINT));
                        } else if self.shared.starting.lock().unwrap().contains(&d.name) {
                            ui.label(quiet("Starting"));
                            ui.spinner();
                        } else {
                            if ui.add(primary("Start")).clicked() {
                                self.start(&d.name);
                            }
                            if ui.button("Delete").clicked() {
                                self.dialog = Some(Dialog::Delete { name: d.name.clone() });
                            }
                        }
                    });
                });
            });
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        ui.heading("Settings");
        card(ui, false, |ui| {
            for (name, hint, value) in [
                (
                    "Folder for Android images",
                    "The engine and the images. New downloads go here.",
                    &mut self.images_dir,
                ),
                (
                    "Folder for device data",
                    "Apps and files of new devices. Existing devices stay where they are.",
                    &mut self.devices_dir,
                ),
            ] {
                let label = ui.label(RichText::new(name).strong());
                ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY)).labelled_by(label.id);
                ui.label(quiet(hint).small());
                ui.add_space(8.0);
            }
            if ui.add(primary("Save")).clicked() {
                let dirs = [&self.images_dir, &self.devices_dir].map(|d| std::path::PathBuf::from(d.trim()));
                if dirs.iter().any(|d| !d.is_absolute()) {
                    self.say("Enter a full path for both folders");
                } else {
                    let mut store = self.store.lock().unwrap();
                    [store.settings.images_dir, store.settings.devices_dir] = dirs;
                    let result = store.save();
                    drop(store);
                    self.say(match result {
                        Ok(()) => "Saved".into(),
                        Err(e) => format!("{e:#}"),
                    });
                }
            }
        });
        card(ui, false, |ui| {
            let mut store = self.store.lock().unwrap();
            let text = RichText::new("Save the state of a device when it stops").strong();
            if ui.checkbox(&mut store.settings.save_state, text).changed()
                && let Err(e) = store.save()
            {
                self.say(format!("{e:#}"));
            }
            ui.label(
                quiet("On: open apps continue where they were, and the start is fast. Off: Android boots fresh. Your apps and files stay either way. Counts from the next start.")
                    .small(),
            );
        });
        card(ui, false, |ui| {
            ui.label(RichText::new("Control Forma from an AI client").strong());
            ui.label(quiet("Add this command as an MCP server. It works on this computer only."));
            let exe = std::env::current_exe().map_or("forma".into(), |p| p.display().to_string());
            let command = format!("{exe} mcp");
            ui.horizontal(|ui| {
                ui.monospace(&command);
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(command.clone());
                }
            });
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.dialog.is_none() {
            // An AI client asked to delete a device: only a click here can allow it.
            let asked = self.shared.disk.lock().unwrap().delete_requests.first().cloned();
            self.dialog = asked.map(|name| Dialog::Delete { name });
        }
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut open = true;
        let modal = Frame::window(&ctx.global_style()).inner_margin(24).corner_radius(14);
        let response = egui::Modal::new(egui::Id::unique("dialog")).frame(modal).show(ctx, |ui| {
            ui.set_width(520.0);
            match &mut dialog {
                Dialog::Licence { image, id, text } => {
                    ui.heading("Google's licence");
                    ui.label(quiet(format!("Google asks you to accept these terms before the download ({id}).")));
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .show(ui, |ui| ui.label(RichText::new(text.as_str()).small()));
                    ui.horizontal(|ui| {
                        if ui.add(primary("Accept and download")).clicked() {
                            open = false;
                            let saved = self.store.lock().unwrap().accept(id, text);
                            let catalog = self.shared.catalog.lock().unwrap().clone();
                            match (saved, catalog) {
                                (Err(e), _) => self.say(format!("{e:#}")),
                                (_, Some(Ok(c))) => self.download(&c, image),
                                _ => {}
                            }
                        }
                        open &= !ui.button("Cancel").clicked();
                    });
                }
                Dialog::Create { image, name } => {
                    ui.heading(format!("New {} device", image.title()));
                    let label = ui.label("Name");
                    ui.text_edit_singleline(name).labelled_by(label.id);
                    ui.label(quiet("One device that can switch between phone, foldable, tablet and desktop."));
                    ui.horizontal(|ui| {
                        if ui.add(primary("Create")).clicked() {
                            open = false;
                            self.page = Page::Devices;
                            let (name, image) = (name.trim().to_string(), image.id.clone());
                            self.background(move |s| s.create_device(&name, &image).map(drop));
                        }
                        open &= !ui.button("Cancel").clicked();
                    });
                }
                Dialog::Delete { name } => {
                    ui.heading(format!("Delete {name}?"));
                    if self.shared.disk.lock().unwrap().delete_requests.contains(name) {
                        ui.label("An AI client asked for this.");
                    }
                    ui.label("All apps and files on this device are removed. This cannot be undone.");
                    ui.horizontal(|ui| {
                        if ui.add(Button::new(RichText::new("Delete device").color(INK)).fill(RED)).clicked() {
                            open = false;
                            let name = name.clone();
                            self.background(move |s| s.delete_device(&name));
                        }
                        if ui.button("Keep it").clicked() {
                            open = false;
                            self.store.lock().unwrap().clear_request(name);
                        }
                    });
                }
            }
        });
        if let (true, Dialog::Delete { name }) = (response.should_close(), &dialog) {
            self.store.lock().unwrap().clear_request(name);
        }
        if open && !response.should_close() {
            self.dialog = Some(dialog);
        } else {
            // The next disk check may be up to a second away; do not reopen from old data.
            self.shared.disk.lock().unwrap().delete_requests.clear();
        }
    }
}

fn touch(session: &Session, ui: &Ui, r: &egui::Response, rect: egui::Rect) {
    let place = |p: egui::Pos2| egui::pos2((p.x - rect.left()) / rect.width(), (p.y - rect.top()) / rect.height());
    if r.is_pointer_button_down_on() {
        r.request_focus();
        let (moved, pressed) = ui.input(|i| (i.pointer.delta() != egui::Vec2::ZERO, i.pointer.any_pressed()));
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
            egui::Event::Text(t) | egui::Event::Paste(t) => session.send(Action::Text(t)),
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

fn progress(ui: &mut Ui, job: &Job) {
    let p = job.control.snapshot();
    if let Some(Err(e)) = &*job.result.lock().unwrap() {
        let color = if e == "Paused" { QUIET } else { RED };
        ui.colored_label(color, format!("{e} · {} of {}", human(p.done), human(p.total)));
        return;
    }
    let part = job.current.lock().unwrap().clone();
    let (fraction, line) = match p.phase {
        Phase::Downloading => {
            let left = p.total.saturating_sub(p.done) as f64 / p.bytes_per_second.max(1.0);
            let time = match p.bytes_per_second {
                s if s < 1.0 => "starting".into(),
                _ if left < 90.0 => format!("{left:.0} s left"),
                _ => format!("{:.0} min left", left / 60.0),
            };
            let speed = format!("{:.1} MB/s", p.bytes_per_second / 1e6);
            (
                p.done as f32 / p.total.max(1) as f32,
                format!("{} of {} · {speed} · {time}", human(p.done), human(p.total)),
            )
        }
        Phase::Checking => (1.0, "Checking the checksum".into()),
        Phase::Unpacking => (1.0, "Unpacking".into()),
    };
    ui.add_space(6.0);
    ui.add(
        egui::ProgressBar::new(fraction)
            .desired_height(10.0)
            .fill(MINT)
            .corner_radius(5)
            .animate(p.phase != Phase::Downloading),
    );
    ui.horizontal(|ui| {
        ui.label(RichText::new(part).small());
        ui.label(quiet(line).small());
    });
    ui.ctx().request_repaint_after(Duration::from_millis(200));
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        egui::Panel::left("sidebar")
            .exact_size(190.0)
            .resizable(false)
            .frame(Frame::new().fill(PANEL).inner_margin(16))
            .show(ui, |ui| self.sidebar(ui));
        let message = self.shared.message.lock().unwrap().clone();
        if let Some(text) = message {
            egui::Panel::bottom("message").frame(Frame::new().fill(CARD).inner_margin(12)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Close").clicked() {
                        *self.shared.message.lock().unwrap() = None;
                    }
                    ui.label(text);
                });
            });
        }
        egui::CentralPanel::default().frame(Frame::new().fill(PAGE).inner_margin(24)).show(ui, |ui| {
            if self.session.is_some() && self.page == Page::Devices {
                return self.device(ui);
            }
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.page {
                Page::Versions => self.versions(ui),
                Page::Devices => self.devices(ui),
                Page::Settings => self.settings(ui),
            });
        });
        let ctx = self.ctx.clone();
        self.dialogs(&ctx);
    }
}

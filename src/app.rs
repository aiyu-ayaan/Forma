//! The Forma window. Disk and network work runs on other threads, so the window always answers.

use crate::android::{self, Skills};
use crate::catalog::{Catalog, Package};
use crate::chrome;
use crate::download::{self, Job, Jobs, Phase, human};
use crate::engine::{self, Running};
use crate::storage::Usage;
use crate::store::{Device, Settings, Sound, Store};
use crate::update;
use crate::window;
use crate::{APP, TITLE};
use anyhow::Result;
use eframe::egui::{self, Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Ui};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MINT: Color32 = Color32::from_rgb(0x5B, 0xE7, 0xA9);
pub const INK: Color32 = Color32::from_rgb(0x0E, 0x1F, 0x19);
pub const PANEL: Color32 = Color32::from_rgb(0x12, 0x17, 0x15);
const PAGE: Color32 = Color32::from_rgb(0x18, 0x1E, 0x1B);
pub const CARD: Color32 = Color32::from_rgb(0x21, 0x29, 0x25);
pub const LINE: Color32 = Color32::from_rgb(0x33, 0x3E, 0x39);
pub const QUIET: Color32 = Color32::from_rgb(0x9D, 0xAD, 0xA6);
pub const RED: Color32 = Color32::from_rgb(0xFF, 0x8A, 0x80);

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Versions,
    Devices,
    Storage,
    Settings,
    About,
    Licences,
}

/// What is on disk, read once a second away from the window.
#[derive(Clone, Default)]
struct Disk {
    installed: HashSet<String>,
    /// Version of Google's Android CLI.
    cli: Option<String>,
    devices: Vec<Device>,
    running: Vec<Running>,
    delete_requests: Vec<String>,
    free: Option<u64>,
    /// Free space for device data. `None`: the folder or its drive is not there.
    devices_free: Option<u64>,
    /// Why a device cannot start, by its name.
    problems: HashMap<String, String>,
}

#[derive(Default)]
struct Shared {
    catalog: Mutex<Option<Result<Arc<Catalog>, String>>>,
    disk: Mutex<Disk>,
    message: Mutex<Option<String>>,
    /// Devices whose window this one opened.
    windows: Mutex<HashSet<String>>,
    /// Devices that Forma works on, with a word for it.
    busy: Mutex<HashMap<String, &'static str>>,
    /// Another start of Forma asked for this window.
    wanted: AtomicBool,
    /// The page to show when the window opens again.
    page: Mutex<Option<Page>>,
    usage: Mutex<Option<Usage>>,
    /// What GitHub said about a newer Forma.
    news: Mutex<Option<Result<update::Found, String>>>,
    /// The check at the start found one that the window has to offer.
    offer: AtomicBool,
    /// The new version is installed and wants to start.
    updated: AtomicBool,
}

/// What the user wants to free.
enum Free {
    Image(String),
    Device(String),
    Many { downloads: bool, states: bool, images: bool },
}

enum Dialog {
    Licence { image: String, id: String, text: String },
    Create { image: Package, name: String },
    Delete { name: String },
    Wipe { name: String },
    Free(Free),
    Update(update::Update),
}

/// What goes on when the window has to open again.
#[derive(Clone)]
struct Kept {
    store: Arc<Mutex<Store>>,
    shared: Arc<Shared>,
    jobs: Jobs,
}

pub struct App {
    ctx: egui::Context,
    store: Arc<Mutex<Store>>,
    shared: Arc<Shared>,
    jobs: Jobs,
    page: Page,
    show_all: bool,
    dialog: Option<Dialog>,
    logo: egui::TextureHandle,
    mark: egui::TextureHandle,
    photo: egui::TextureHandle,
    images_dir: String,
    devices_dir: String,
    scan_dir: String,
    /// Ends the watch of the disk together with this window.
    alive: Arc<()>,
}

pub fn run() -> Result<()> {
    let store = Store::open()?;
    let Some(only) = store.only_window()? else { return Ok(()) };
    let kept = Kept { store: Arc::new(Mutex::new(store)), shared: Arc::default(), jobs: Jobs::default() };
    loop {
        window(kept.clone())?;
        if kept.shared.updated.load(Ordering::Relaxed) {
            drop(only);
            return update::restart();
        }
        // Wayland lets no program raise its window, but a new window opens in front.
        if !kept.shared.wanted.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
    }
}

fn window(kept: Kept) -> Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo/kit/icon-192.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_app_id(APP)
            .with_decorations(false)
            .with_inner_size([820.0, 560.0])
            .with_min_inner_size([560.0, 380.0])
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(APP, options, Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, kept)?))))
        .map_err(|e| anyhow::anyhow!("The window could not open: {e}"))
}

pub fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = [8.0, 6.0].into();
        s.spacing.button_padding = [10.0, 5.0].into();
        for (kind, size) in [
            (egui::TextStyle::Heading, 18.0),
            (egui::TextStyle::Body, 13.5),
            (egui::TextStyle::Button, 13.5),
            (egui::TextStyle::Small, 11.5),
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
        .corner_radius(10)
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui)
        })
        .inner
}

/// Starts a group of settings.
fn group(ui: &mut Ui, title: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).size(15.0).color(MINT));
    ui.separator();
}

/// One setting: what it is on the left, its control on the right, or below when the window is narrow.
fn row(ui: &mut Ui, name: &str, hint: &str, control: impl FnOnce(&mut Ui, egui::Id)) {
    const NAMES: f32 = 210.0;
    let about = |ui: &mut Ui| {
        let label = ui.label(RichText::new(name).strong());
        ui.label(quiet(hint).small());
        label.id
    };
    ui.add_space(6.0);
    if ui.available_width() < 2.2 * NAMES {
        let label = about(ui);
        control(ui, label);
    } else {
        ui.horizontal_top(|ui| {
            let label = ui
                .vertical(|ui| {
                    ui.set_width(NAMES);
                    about(ui)
                })
                .inner;
            ui.add_space(12.0);
            ui.vertical(|ui| control(ui, label));
        });
    }
    ui.add_space(6.0);
}

/// Opens a page in the browser. The library that egui offers for it brings twenty more along.
fn browse(url: &str) {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    let _ = engine::detach(std::process::Command::new(program).arg(url)).spawn();
}

/// The libraries inside Forma, written by `scripts/acknowledgements.py`.
#[derive(serde::Deserialize)]
struct Credits {
    items: Vec<Credit>,
    texts: Vec<String>,
}

#[derive(serde::Deserialize)]
struct Credit {
    name: String,
    licence: String,
    url: String,
    /// Places in `Credits::texts`; many libraries share a text.
    texts: Vec<usize>,
}

fn credits() -> &'static Credits {
    static CREDITS: std::sync::LazyLock<Credits> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("../assets/acknowledgements.json")).expect("the list is part of the program")
    });
    &CREDITS
}

/// Release notes. shortcut: only headings and points are shown as such, a Markdown renderer when notes need more.
fn notes(ui: &mut Ui, text: &str, height: f32) {
    egui::ScrollArea::vertical().id_salt("notes").max_height(height).show(ui, |ui| {
        for line in text.lines() {
            let line = line.replace("**", "").replace('`', "");
            match (line.trim_start_matches('#'), line.strip_prefix("- ")) {
                (title, _) if title.len() < line.len() => _ = ui.label(RichText::new(title.trim()).strong()),
                (_, Some(point)) => _ = ui.label(quiet(format!("• {point}")).small()),
                _ => _ = ui.label(quiet(line).small()),
            }
        }
    });
}

fn path_field(ui: &mut Ui, value: &mut String, hint: &str) -> egui::Response {
    ui.add(
        egui::TextEdit::singleline(value).hint_text(hint).margin(Margin::symmetric(10, 7)).desired_width(f32::INFINITY),
    )
}

/// Options side by side, of which one counts.
fn choice<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) {
    Frame::new().fill(PANEL).corner_radius(10).inner_margin(3).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for (option, name) in options {
                ui.selectable_value(value, *option, *name);
            }
        });
    });
}

impl App {
    fn new(ctx: &egui::Context, kept: Kept) -> std::io::Result<Self> {
        style(ctx);
        let picture = |name: &str, png: &[u8]| {
            let png = eframe::icon_data::from_png_bytes(png).expect("the picture is part of the program");
            let image = egui::ColorImage::from_rgba_unmultiplied([png.width as usize, png.height as usize], &png.rgba);
            let smooth = egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
            ctx.load_texture(name, image, smooth)
        };
        let Kept { store, shared, jobs } = kept;
        let page = shared.page.lock().unwrap().take().unwrap_or(Page::Versions);
        let dirs = {
            let store = store.lock().unwrap();
            [&store.settings.images_dir, &store.settings.devices_dir].map(|d| d.display().to_string())
        };
        let [images_dir, devices_dir] = dirs;
        let app = Self {
            ctx: ctx.clone(),
            images_dir,
            devices_dir,
            alive: Arc::new(()),
            scan_dir: String::new(),
            page,
            store,
            shared,
            jobs,
            show_all: false,
            dialog: None,
            logo: picture("logo", include_bytes!("../assets/logo/kit/forma-horizontal-mono-5be7a9-1200.png")),
            mark: picture("mark", include_bytes!("../assets/logo/kit/favicon-32.png")),
            photo: picture("photo", include_bytes!("../assets/developer.png")),
        };
        if !matches!(*app.shared.catalog.lock().unwrap(), Some(Ok(_))) {
            app.load_catalog();
        }
        app.watch_disk();
        let check = app.store.lock().unwrap().settings.check_updates && update::Kind::find().is_some();
        if check && app.shared.news.lock().unwrap().is_none() {
            app.check_updates(true);
        }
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
        let alive = Arc::downgrade(&self.alive);
        std::thread::spawn(move || {
            while alive.strong_count() > 0 {
                let store = store.lock().unwrap().clone();
                let devices = store.devices();
                let mut ids = vec!["emulator".to_string()];
                if let Some(Ok(c)) = &*shared.catalog.lock().unwrap() {
                    ids.extend(c.images.iter().map(|i| i.id.clone()));
                }
                ids.retain(|id| store.installed_revision(id).is_some());
                let disk = Disk {
                    installed: ids.into_iter().collect(),
                    cli: android::version(&store),
                    delete_requests: devices
                        .iter()
                        .filter(|d| store.delete_requested(&d.name))
                        .map(|d| d.name.clone())
                        .collect(),
                    running: engine::running(&devices),
                    problems: devices
                        .iter()
                        .filter_map(|d| Some((d.name.clone(), store.check_start(d).err()?.to_string())))
                        .collect(),
                    devices,
                    free: fs4::available_space(&store.settings.images_dir).ok(),
                    devices_free: fs4::available_space(&store.settings.devices_dir).ok(),
                };
                *shared.disk.lock().unwrap() = disk;
                ctx.request_repaint();
                for _ in 0..5 {
                    if store.window_wanted() {
                        shared.wanted.store(true, Ordering::Relaxed);
                        ctx.request_repaint();
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        });
    }

    /// Another start of Forma asked for this window.
    fn come_forward(&self) {
        if !self.shared.wanted.load(Ordering::Relaxed) {
            return;
        }
        let ctx = &self.ctx;
        let in_front = ctx.input(|i| i.viewport().focused == Some(true));
        if in_front || std::env::var_os("WAYLAND_DISPLAY").is_none() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.shared.wanted.store(false, Ordering::Relaxed);
        } else {
            *self.shared.page.lock().unwrap() = Some(self.page);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Like `background`, and the device shows `word` for that time.
    fn work_on(&self, name: &str, word: &'static str, work: impl FnOnce(&Store) -> Result<()> + Send + 'static) {
        let (name, shared) = (name.to_string(), self.shared.clone());
        shared.busy.lock().unwrap().insert(name.clone(), word);
        self.background(move |store| {
            let result = work(store);
            shared.busy.lock().unwrap().remove(&name);
            result
        });
    }

    /// Asks for a folder and moves the device there.
    fn move_device(&self, name: &str) {
        let (device, shared) = (name.to_string(), self.shared.clone());
        self.work_on(name, "Moving", move |store| {
            let title = format!("Folder for {device}");
            let Some(folder) = rfd::FileDialog::new().set_title(title).pick_folder() else { return Ok(()) };
            store.move_device(&device, &folder)?;
            *shared.message.lock().unwrap() = Some(format!("{device} is now in {}", folder.display()));
            Ok(())
        });
    }

    fn install_apk(&self, r: &Running) {
        let (r, shared) = (r.clone(), self.shared.clone());
        let name = r.name.clone();
        self.work_on(&name, "Installing", move |_| {
            let Some(apk) = crate::tools::pick_apk() else { return Ok(()) };
            engine::install(&r, &apk)?;
            *shared.message.lock().unwrap() = Some(format!("The app is installed on {}", r.name));
            Ok(())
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

    /// Opens the device in its own process, which also starts it. Both outlive this window.
    fn open(&self, name: &str, cold: bool) {
        let (name, shared) = (name.to_string(), self.shared.clone());
        shared.windows.lock().unwrap().insert(name.clone());
        self.background(move |_| {
            let result = open_window(&name, cold);
            shared.windows.lock().unwrap().remove(&name);
            result
        });
    }

    fn make_default(&self, name: &str) {
        let mut store = self.store.lock().unwrap();
        store.settings.default_device = Some(name.into());
        if let Err(e) = store.save() {
            self.say(format!("{e:#}"));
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
        ui.image((self.logo.id(), size * (112.0 / size.x)));
        if cfg!(feature = "dev") {
            ui.label(RichText::new("Dev").color(MINT).small());
        }
        ui.add_space(12.0);
        for (page, name) in [
            (Page::Versions, "Android versions"),
            (Page::Devices, "Devices"),
            (Page::Storage, "Storage"),
            (Page::Settings, "Settings"),
            (Page::About, "About"),
        ] {
            let on = self.page == page || (page, self.page) == (Page::About, Page::Licences);
            let text = RichText::new(name).color(if on { MINT } else { QUIET });
            let button = Button::new(text)
                .fill(if on { INK } else { Color32::TRANSPARENT })
                .min_size([ui.available_width(), 28.0].into());
            if ui.add(button).clicked() {
                self.page = page;
                if page == Page::Storage {
                    self.measure();
                }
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
        if let Some(p) = &catalog.cli {
            ui.add_space(8.0);
            ui.label(RichText::new("Optional, for AI agents").strong());
            self.cli_card(ui, &catalog, p);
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

    fn cli_card(&mut self, ui: &mut Ui, catalog: &Catalog, p: &Package) {
        let version = self.shared.disk.lock().unwrap().cli.clone();
        let job = self.jobs.get(&p.id);
        let running = job.as_ref().is_some_and(|j| j.result.lock().unwrap().is_none());
        card(ui, false, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(p.title()).size(14.5).strong());
                    ui.label(quiet(match &version {
                        Some(v) => format!("Version {v}"),
                        None => "Android docs, Compose previews, profiler, APK analysis, Crashlytics".into(),
                    }));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if running {
                        return;
                    }
                    let label = match (&version, &job) {
                        (Some(_), _) => "Update".into(),
                        (None, Some(_)) => "Resume".into(),
                        (None, None) => format!("Download {}", human(p.size)),
                    };
                    if ui.button(label).clicked() {
                        self.download(catalog, &p.id);
                    }
                });
            });
            if version.is_some() && !running {
                ui.horizontal(|ui| {
                    let hint = "Google's instructions for AI agents. They go into the folders of the agents you use, \
                                like .claude in your home folder";
                    ui.label(quiet("Skills").small()).on_hover_text(hint);
                    for (name, what) in
                        [("Add the basic one", Skills::Basic), ("Add all", Skills::All), ("Update", Skills::Update)]
                    {
                        if ui.small_button(name).on_hover_text(hint).clicked() {
                            let shared = self.shared.clone();
                            self.background(move |store| {
                                let done = android::skills(store, what)?;
                                *shared.message.lock().unwrap() = Some(done.into());
                                Ok(())
                            });
                        }
                    }
                });
            }
            // A finished job has nothing left to say.
            if let Some(job) = job.filter(|j| !matches!(&*j.result.lock().unwrap(), Some(Ok(())))) {
                progress(ui, &job);
            }
        });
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
                    ui.label(RichText::new(p.title()).size(if best { 17.0 } else { 14.5 }).strong());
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
        ui.label(quiet("Each device opens in its own window. Devices keep running when this window closes."));
        let disk = self.shared.disk.lock().unwrap().clone();
        if disk.devices.is_empty() {
            ui.label(quiet("No device yet. Download an Android version, then create a device from it."));
            if ui.add(primary("Choose a version")).clicked() {
                self.page = Page::Versions;
            }
        }
        let default = self.store.lock().unwrap().default_device().map(|d| d.name);
        for d in &disk.devices {
            let opened = self.shared.windows.lock().unwrap().contains(&d.name);
            let busy = self.shared.busy.lock().unwrap().get(&d.name).copied();
            let runs = disk.running.iter().find(|r| r.name == d.name);
            card(ui, false, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&d.name).size(14.5).strong());
                            if Some(&d.name) == default.as_ref() {
                                ui.label(RichText::new("Default").color(MINT).small());
                            } else if ui.small_button("Make default").clicked() {
                                self.make_default(&d.name);
                            }
                        });
                        ui.label(quiet(d.image.split(';').nth(1).unwrap_or_default().replace("android-", "API ")));
                        ui.label(quiet(d.dir.display().to_string()).small());
                        if let Some(problem) = disk.problems.get(&d.name).filter(|_| runs.is_none() && busy.is_none()) {
                            ui.label(RichText::new(problem).color(RED).small());
                        }
                    });
                    let copies: Vec<Running> = engine::copies(&disk.running, &d.name).cloned().collect();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(word) = busy {
                            ui.label(quiet(word));
                            ui.spinner();
                        } else if !copies.is_empty() {
                            let count = copies.len();
                            if ui.button("Stop").on_hover_text("Everything on the copies is lost").clicked() {
                                self.background(move |_| copies.iter().try_for_each(engine::stop));
                            }
                            ui.label(RichText::new(format!("Throwaway copies running: {count}")).color(MINT));
                        } else if let Some(r) = runs {
                            if !opened && ui.add(primary("Open")).clicked() {
                                self.open(&d.name, false);
                            }
                            if ui.button("Stop").clicked() {
                                let r = r.clone();
                                self.background(move |_| engine::stop(&r));
                            }
                            if ui.button("Install APK").clicked() {
                                self.install_apk(r);
                            }
                            ui.label(RichText::new(format!("Running · {}", r.serial)).color(MINT));
                        } else if opened {
                            ui.label(quiet("Starting"));
                            ui.spinner();
                        } else {
                            if ui.add(primary("Start")).clicked() {
                                self.open(&d.name, false);
                            }
                            if ui.button("Cold boot").on_hover_text("Boot Android fresh this time").clicked() {
                                self.open(&d.name, true);
                            }
                            ui.menu_button("More", |ui| {
                                if ui.button("Move to another folder").clicked() {
                                    self.move_device(&d.name);
                                }
                                if ui.button("Wipe").on_hover_text("Remove all apps and files").clicked() {
                                    self.dialog = Some(Dialog::Wipe { name: d.name.clone() });
                                }
                                if ui.button("Delete").clicked() {
                                    self.dialog = Some(Dialog::Delete { name: d.name.clone() });
                                }
                            });
                        }
                    });
                });
            });
        }
    }

    /// Reads the sizes away from the window.
    fn measure(&self) {
        let shared = self.shared.clone();
        self.background(move |store| {
            let usage = store.usage();
            *shared.usage.lock().unwrap() = Some(usage);
            Ok(())
        });
    }

    fn storage(&mut self, ui: &mut Ui) {
        ui.heading("Storage");
        let Some(usage) = self.shared.usage.lock().unwrap().clone() else {
            ui.spinner();
            return;
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Forma uses {}", human(usage.total()))).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary("Clean up")).clicked() {
                    let free = Free::Many { downloads: usage.downloads > 0, states: false, images: false };
                    self.dialog = Some(Dialog::Free(free));
                }
                if ui.button("Measure again").clicked() {
                    self.measure();
                }
            });
        });

        group(ui, "Devices");
        if usage.devices.is_empty() {
            ui.label(quiet("No device yet."));
        }
        let running = self.shared.disk.lock().unwrap().running.clone();
        for d in &usage.devices {
            card(ui, false, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(format!("{} · {}", d.name, human(d.total()))).strong());
                        for (name, size) in [
                            ("Apps and files", d.files),
                            ("Saved state for the quick boot", d.state),
                            ("Your snapshots", d.snapshots),
                            ("Cache", d.cache),
                        ] {
                            if size > 0 {
                                ui.label(quiet(format!("{name}: {}", human(size))).small());
                            }
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.shared.busy.lock().unwrap().contains_key(&d.name) {
                            ui.spinner();
                        } else if running.iter().any(|r| r.name == d.name) {
                            ui.label(quiet("Stop it to free space"));
                        } else {
                            if ui.button("Wipe").on_hover_text("Remove all apps and files").clicked() {
                                self.dialog = Some(Dialog::Wipe { name: d.name.clone() });
                            }
                            let clear = Button::new("Clear state and cache");
                            if ui.add_enabled(d.clearable() > 0, clear).clicked() {
                                self.dialog = Some(Dialog::Free(Free::Device(d.name.clone())));
                            }
                        }
                    });
                });
            });
        }

        group(ui, "Android versions");
        for i in &usage.images {
            card(ui, false, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(format!("{} · {}", image_name(&i.id), human(i.size))).strong());
                        let mut about = if i.users.is_empty() {
                            "No device uses it".into()
                        } else {
                            format!("Used by {}", i.users.join(", "))
                        };
                        if i.linked {
                            about += ". The files are in another folder and do not count here";
                        }
                        ui.label(quiet(about).small());
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(i.users.is_empty(), Button::new("Remove")).clicked() {
                            self.dialog = Some(Dialog::Free(Free::Image(i.id.clone())));
                        }
                    });
                });
            });
        }

        group(ui, "Other");
        ui.label(format!("Emulator engine: {}", human(usage.engine)));
        ui.label(format!("Unfinished downloads: {}", human(usage.downloads)));
    }

    fn free(&self, what: Free) {
        let shared = self.shared.clone();
        let work = move |store: &Store| {
            let result = match what {
                Free::Image(id) => store.remove_image(&id),
                Free::Device(name) => store.clear_device(&name),
                Free::Many { downloads, states, images } => (|| {
                    let usage = store.usage();
                    if downloads {
                        store.clear_downloads()?;
                    }
                    if images {
                        usage.unused().try_for_each(|i| store.remove_image(&i.id))?;
                    }
                    if states {
                        let running = engine::running(&store.devices());
                        let stopped = |name: &str| running.iter().all(|r| r.name != name);
                        let mut devices = usage.devices.iter().filter(|d| d.clearable() > 0 && stopped(&d.name));
                        devices.try_for_each(|d| store.clear_device(&d.name))?;
                    }
                    Ok(())
                })(),
            };
            // Also after an error, because a part may be gone.
            let usage = store.usage();
            *shared.usage.lock().unwrap() = Some(usage);
            result
        };
        self.background(work);
    }

    fn settings(&mut self, ui: &mut Ui) {
        ui.set_max_width(ui.available_width().min(780.0));
        ui.heading("Settings");

        group(ui, "Storage");
        let disk = self.shared.disk.lock().unwrap().clone();
        let saved = {
            let store = self.store.lock().unwrap();
            [&store.settings.images_dir, &store.settings.devices_dir].map(|d| d.display().to_string())
        };
        for (name, hint, value, saved, free) in [
            (
                "Android images",
                "The engine and every version you download.",
                &mut self.images_dir,
                &saved[0],
                disk.free,
            ),
            (
                "Device data",
                "Apps and files of new devices. To move an existing one, use More on the page Devices.",
                &mut self.devices_dir,
                &saved[1],
                disk.devices_free,
            ),
        ] {
            row(ui, name, hint, |ui, label| {
                path_field(ui, value, "Full path of a folder").labelled_by(label);
                if value != saved {
                    ui.label(quiet("Not saved yet").small());
                } else if let Some(free) = free {
                    ui.label(quiet(format!("{} free on this drive", human(free))).small());
                } else {
                    ui.label(quiet("Not there yet. If it is on another drive, connect that drive first.").small());
                }
            });
        }
        if [&self.images_dir, &self.devices_dir] != [&saved[0], &saved[1]] {
            row(ui, "", "", |ui, _| {
                ui.horizontal(|ui| {
                    if ui.add(primary("Save folders")).clicked() {
                        self.save_folders();
                    }
                    if ui.button("Undo").clicked() {
                        [self.images_dir, self.devices_dir] = saved;
                    }
                });
            });
        }
        row(
            ui,
            "Files you already have",
            "Finds images and devices in a folder of Forma or an Android SDK. Nothing is copied.",
            |ui, label| {
                path_field(ui, &mut self.scan_dir, "Full path of a folder").labelled_by(label);
                if ui.add_enabled(!self.scan_dir.trim().is_empty(), Button::new("Scan folder")).clicked() {
                    self.scan();
                }
            },
        );

        group(ui, "Devices");
        let mut store = self.store.lock().unwrap();
        let ours = |s: &Settings| (s.save_state, s.sound, s.copies, s.max_copies, s.sleep_after);
        let before = ours(&store.settings);
        row(ui, "Next start", "Your apps and files stay either way.", |ui, _| {
            let quick = &mut store.settings.save_state;
            choice(ui, quick, &[(true, "Quick boot"), (false, "Cold boot")]);
            ui.label(
                quiet(if *quick {
                    "Saves the state when a device stops, so open apps continue where they were."
                } else {
                    "Saves no state. Android boots fresh every time, which takes longer."
                })
                .small(),
            );
        });
        row(ui, "Sound on this computer", "Changes count from the next start of a device.", |ui, _| {
            let sound = &mut store.settings.sound;
            choice(ui, sound, &[(Sound::Window, "With a window"), (Sound::Always, "Always"), (Sound::Never, "Never")]);
            ui.label(
                quiet(match sound {
                    Sound::Window => "You hear devices that have a window. Headless devices stay silent.",
                    Sound::Always => "You hear headless devices too.",
                    Sound::Never => "No device makes a sound here.",
                })
                .small(),
            );
        });
        row(ui, "Sleep when not used", "Wakes when you click the device or an AI agent uses it.", |ui, _| {
            let after = &mut store.settings.sleep_after;
            choice(ui, after, &[(0, "Never"), (5, "5 min"), (15, "15 min"), (30, "30 min")]);
            ui.label(
                quiet(match after {
                    0 => "A device keeps its memory until you stop it.",
                    _ => {
                        "Saves the state and frees memory, processor and graphics. adb loses the device until it wakes."
                    }
                })
                .small(),
            );
        });
        let hint = "Copies of a device that change nothing on it, for tests and AI agents.";
        row(ui, "Throwaway copies", hint, |ui, _| {
            choice(ui, &mut store.settings.copies, &[(false, "Off"), (true, "On")]);
            if store.settings.copies {
                ui.horizontal(|ui| {
                    let label = ui.label("At most");
                    let most = egui::DragValue::new(&mut store.settings.max_copies).range(1..=16);
                    ui.add(most).labelled_by(label.id);
                    ui.label("at once");
                });
            }
            ui.label(
                quiet(if store.settings.copies {
                    "Each copy takes about 5 GB of memory. AI agents may also run several devices at once."
                } else {
                    "AI agents use the device that already runs and start no second one. They cannot change this."
                })
                .small(),
            );
        });
        if before != ours(&store.settings)
            && let Err(e) = store.save()
        {
            self.say(format!("{e:#}"));
        }
        drop(store);

        group(ui, "AI clients");
        row(ui, "MCP server", "Lets an AI client on this computer start and control devices.", |ui, _| {
            let exe = crate::cli::program().map_or("forma".into(), |p| p.display().to_string());
            let command = format!("{exe} mcp");
            Frame::new().fill(PANEL).corner_radius(8).inner_margin(Margin::symmetric(10, 7)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.monospace(&command);
            });
            if ui.button("Copy command").clicked() {
                ui.ctx().copy_text(command);
            }
        });
    }

    fn news(&self) -> Option<Result<update::Found, String>> {
        self.shared.news.lock().unwrap().clone()
    }

    /// Asks GitHub for a newer Forma. `offer` shows it at once, unless the user chose Later for it.
    fn check_updates(&self, offer: bool) {
        *self.shared.news.lock().unwrap() = None;
        let skipped = self.store.lock().unwrap().settings.skipped_update.clone();
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let found = update::check().map_err(|e| format!("{e:#}"));
            let new = found.as_ref().ok().and_then(|f| f.update.as_ref());
            let wanted = offer && new.is_some_and(|u| Some(&u.version) != skipped.as_ref());
            *shared.news.lock().unwrap() = Some(found);
            shared.offer.store(wanted, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    fn update(&self, new: update::Update) {
        let store = self.store.lock().unwrap().clone();
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        self.jobs.run(update::ID, move |job| {
            *job.current.lock().unwrap() = format!("Forma {}", new.version);
            let done = update::install(&store, &new, &job.control);
            if done.is_ok() {
                shared.updated.store(true, Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
            done
        });
    }

    fn about(&mut self, ui: &mut Ui) {
        ui.set_max_width(ui.available_width().min(780.0));
        ui.heading("About");
        let kind = update::Kind::find();

        group(ui, "Forma");
        for (name, value) in [
            ("Version", update::VERSION),
            ("Installed as", kind.map_or("Built from source", |k| k.name())),
            ("Privacy", "Your devices and settings stay on this computer. Forma collects nothing."),
        ] {
            row(ui, name, "", |ui, _| _ = ui.label(value));
        }
        row(ui, "Source code", "", |ui, _| {
            _ = ui.hyperlink_to("github.com/aiyu-ayaan/Forma", env!("CARGO_PKG_REPOSITORY"))
        });

        group(ui, "Updates");
        if kind.is_none() {
            ui.label(quiet("This Forma was built from source, so it does not update itself."));
        } else {
            self.updates(ui);
        }

        group(ui, "Developer");
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            ui.add(egui::Image::new((self.photo.id(), [80.0, 80.0].into())).corner_radius(40).alt_text("Photo"));
            ui.label(RichText::new("aiyu-ayaan").size(16.0).strong());
            ui.label(quiet("Designed and built by one developer."));
            ui.hyperlink_to("github.com/aiyu-ayaan", "https://github.com/aiyu-ayaan");
            ui.hyperlink_to("aiyu.co.in", "https://aiyu.co.in");
        });

        group(ui, "Open source");
        ui.label("Forma is free software under the Apache License 2.0.");
        ui.horizontal(|ui| {
            if ui.button("Acknowledgements").clicked() {
                self.page = Page::Licences;
            }
            ui.label(quiet("The open source libraries inside Forma and their licences").small());
        });
        ui.add_space(6.0);
        let google = "Google's emulator engine and Android images come from Google under its own terms. Android is a \
                      trademark of Google LLC. Forma is not affiliated with Google.";
        ui.label(quiet(google).small());
    }

    fn licences(&mut self, ui: &mut Ui) {
        ui.set_max_width(ui.available_width().min(780.0));
        if ui.button("Back to About").clicked() {
            self.page = Page::About;
        }
        ui.heading("Acknowledgements");
        let Credits { items, texts } = credits();
        ui.label(quiet(format!(
            "Forma contains these {} open source works. Thank you to everyone behind them.",
            items.len()
        )));
        ui.add_space(6.0);
        for item in items {
            let title = format!("{}   {}", item.name, item.licence);
            egui::CollapsingHeader::new(title).id_salt(&item.name).show(ui, |ui| {
                ui.hyperlink(&item.url);
                for text in item.texts.iter().filter_map(|t| texts.get(*t)) {
                    ui.separator();
                    ui.label(quiet(text).small());
                }
            });
        }
    }

    fn updates(&mut self, ui: &mut Ui) {
        let job = self.jobs.get(update::ID);
        let running = job.as_ref().is_some_and(|j| j.result.lock().unwrap().is_none());
        let news = self.news();
        row(ui, "Newer version", "From the releases on GitHub.", |ui, _| {
            match &news {
                None => _ = ui.label(quiet("Not checked yet")),
                Some(Err(e)) => _ = ui.colored_label(RED, e),
                Some(Ok(update::Found { update: None, .. })) => _ = ui.label("You have the newest version"),
                Some(Ok(update::Found { update: Some(new), .. })) => {
                    ui.label(RichText::new(format!("Forma {} is available", new.version)).color(MINT));
                    if !running && ui.add(primary(format!("Update, {}", human(new.size)))).clicked() {
                        self.update(new.clone());
                    }
                }
            }
            if let Some(job) = &job {
                progress(ui, job);
            }
            if !running && ui.button("Check now").clicked() {
                self.check_updates(false);
            }
        });
        row(
            ui,
            "Check when Forma opens",
            "Asks GitHub and shows a newer version. Nothing installs by itself.",
            |ui, _| {
                let mut store = self.store.lock().unwrap();
                let before = store.settings.check_updates;
                choice(ui, &mut store.settings.check_updates, &[(true, "On"), (false, "Off")]);
                if store.settings.check_updates != before
                    && let Err(e) = store.save()
                {
                    self.say(format!("{e:#}"));
                }
            },
        );
        if let Some(Ok(found)) = news.filter(|n| n.as_ref().is_ok_and(|f| !f.notes.is_empty())) {
            ui.label(
                RichText::new(format!("What is new in {}", found.update.map_or(update::VERSION.into(), |u| u.version)))
                    .strong(),
            );
            notes(ui, &found.notes, 220.0);
        }
    }

    fn save_folders(&self) {
        let dirs = [&self.images_dir, &self.devices_dir].map(|d| std::path::PathBuf::from(d.trim()));
        if dirs.iter().any(|d| !d.is_absolute()) {
            return self.say("Enter a full path for both folders");
        }
        let mut store = self.store.lock().unwrap();
        [store.settings.images_dir, store.settings.devices_dir] = dirs;
        let result = store.save();
        drop(store);
        self.say(result.map_or_else(|e| format!("{e:#}"), |()| "Folders saved".into()));
    }

    fn scan(&self) {
        let folder = std::path::PathBuf::from(self.scan_dir.trim());
        if !folder.is_absolute() {
            return self.say("Enter the full path of the folder");
        }
        let shared = self.shared.clone();
        self.background(move |store| {
            let found = store.scan(&folder)?;
            let text = if found.is_empty() { "Nothing new".into() } else { found.join("\n") };
            *shared.message.lock().unwrap() = Some(text);
            Ok(())
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.dialog.is_none() {
            // An AI client asked to delete a device: only a click here can allow it.
            let asked = self.shared.disk.lock().unwrap().delete_requests.first().cloned();
            self.dialog = asked.map(|name| Dialog::Delete { name });
            if self.dialog.is_none() && self.shared.offer.swap(false, Ordering::Relaxed) {
                self.dialog = self.news().and_then(|n| Some(Dialog::Update(n.ok()?.update?)));
            }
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
                Dialog::Update(new) => {
                    ui.heading(format!("Forma {} is available", new.version));
                    ui.label(quiet(format!("You have {}. Your devices and settings stay.", update::VERSION)));
                    if let Some(Ok(found)) = self.news() {
                        notes(ui, &found.notes, 280.0);
                    }
                    ui.horizontal(|ui| {
                        if ui.add(primary(format!("Update, {}", human(new.size)))).clicked() {
                            open = false;
                            self.page = Page::About;
                            self.update(new.clone());
                        }
                        if ui.button("Later").clicked() {
                            open = false;
                            let mut store = self.store.lock().unwrap();
                            store.settings.skipped_update = Some(new.version.clone());
                            if let Err(e) = store.save() {
                                self.say(format!("{e:#}"));
                            }
                        }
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
                Dialog::Free(what) => {
                    let usage = self.shared.usage.lock().unwrap().clone().unwrap_or_default();
                    let ready = match what {
                        Free::Image(id) => {
                            ui.heading(format!("Remove {}?", image_name(id)));
                            ui.label("You can download it again later.");
                            true
                        }
                        Free::Device(name) => {
                            ui.heading(format!("Clear the saved state and cache of {name}?"));
                            ui.label("Apps, files and your snapshots stay. The next start boots Android fresh.");
                            true
                        }
                        Free::Many { downloads, states, images } => {
                            ui.heading("Clean up");
                            let state = usage.devices.iter().map(|d| d.clearable()).sum();
                            let image = usage.unused().map(|i| i.size).sum();
                            for (value, name, size, warning) in [
                                (&mut *downloads, "Unfinished downloads", usage.downloads, "They start from zero."),
                                (
                                    &mut *states,
                                    "Saved states and caches of stopped devices",
                                    state,
                                    "Open apps lose what they have not saved. Installed apps and files stay.",
                                ),
                                (
                                    &mut *images,
                                    "Android versions without a device",
                                    image,
                                    "A new device needs the download again.",
                                ),
                            ] {
                                let text = format!("{name} · {}", human(size));
                                ui.add_enabled(size > 0, egui::Checkbox::new(value, text));
                                ui.label(quiet(warning).small());
                            }
                            ui.label("To remove the apps and files of a device too, use Wipe on that device.");
                            *downloads || *states || *images
                        }
                    };
                    ui.add_space(6.0);
                    ui.label("This cannot be undone.");
                    ui.horizontal(|ui| {
                        let remove = Button::new(RichText::new("Remove").color(INK)).fill(RED);
                        if ui.add_enabled(ready, remove).clicked() {
                            open = false;
                            let nothing = Free::Many { downloads: false, states: false, images: false };
                            self.free(std::mem::replace(what, nothing));
                        }
                        open &= !ui.button("Cancel").clicked();
                    });
                }
                Dialog::Wipe { name } => {
                    ui.heading(format!("Wipe {name}?"));
                    ui.label(
                        "All apps, files and snapshots on this device are removed, and it starts like new. \
                         This cannot be undone.",
                    );
                    ui.horizontal(|ui| {
                        if ui.add(Button::new(RichText::new("Wipe device").color(INK)).fill(RED)).clicked() {
                            open = false;
                            let device = name.clone();
                            let shared = self.shared.clone();
                            self.work_on(name, "Wiping", move |s| {
                                let result = s.wipe_device(&device);
                                *shared.usage.lock().unwrap() = Some(s.usage());
                                result
                            });
                        }
                        open &= !ui.button("Keep it").clicked();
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

/// From an id like `system-images;android-37.2;google_apis_playstore;x86_64`.
fn image_name(id: &str) -> String {
    let mut parts = id.split(';').skip(1);
    let api = parts.next().unwrap_or(id).replace("android-", "API ");
    let store = parts.next().is_some_and(|tag| tag.contains("playstore"));
    format!("{api}, {}", if store { "Play Store" } else { "Google APIs" })
}

/// Waits until the window of the device closes, and returns what it could not do.
fn open_window(name: &str, cold: bool) -> Result<()> {
    window::outcome(window::spawn(name, cold)?.wait_with_output()?)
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
        Phase::Finishing => (1.0, "Google's launcher gets it from Google".into()),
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
        let ctx = self.ctx.clone();
        let maximized = ctx.input(|i| i.viewport().maximized == Some(true));
        chrome::frame_controls(ui, ctx.content_rect(), maximized);
        chrome::titlebar(ui, Some(&self.mark), TITLE, true);

        egui::Panel::left("sidebar")
            .exact_size(148.0)
            .resizable(false)
            .frame(Frame::new().fill(PANEL).inner_margin(12))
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
        egui::CentralPanel::default().frame(Frame::new().fill(PAGE).inner_margin(16)).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.page {
                Page::Versions => self.versions(ui),
                Page::Devices => self.devices(ui),
                Page::Storage => self.storage(ui),
                Page::Settings => self.settings(ui),
                Page::About => self.about(ui),
                Page::Licences => self.licences(ui),
            });
        });
        let ctx = self.ctx.clone();
        self.dialogs(&ctx);
        chrome::window_border(&ctx, maximized);
        self.come_forward();
        self.ctx.output_mut(|o| {
            o.commands.retain(|c| match c {
                egui::OutputCommand::OpenUrl(link) => {
                    browse(&link.url);
                    false
                }
                _ => true,
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_library_comes_with_its_licence() {
        let Credits { items, texts } = credits();
        for item in items {
            assert!(!item.licence.is_empty() && item.url.starts_with("https://"), "{}", item.name);
            assert!(!item.texts.is_empty() && item.texts.iter().all(|t| *t < texts.len()), "{}", item.name);
        }
    }
}

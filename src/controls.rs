//! The window "Extended controls" of a device: calls, messages, sensors and the like, as in the Android Emulator.

use crate::app::{CARD, MINT, PANEL, QUIET, RED};
use crate::engine::{self, Running};
use crate::store::valid_name;
use crate::tools::{Files, Logs, Ports};
use anyhow::Result;
use eframe::egui::{self, Button, Frame, Id, RichText, Slider, TextEdit, Ui, ViewportBuilder, ViewportId};
use std::fs;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

const PAGES: [&str; 11] = [
    "Phone",
    "Cellular",
    "Battery",
    "Fingerprint",
    "Sensors",
    "Location",
    "Snapshots",
    "Clipboard",
    "Files and apps",
    "Ports",
    "Log",
];
pub const FILES: usize = 8;
pub const LOG: usize = 10;

/// Name for the engine, name for people, unit, smallest and largest value.
const SENSORS: [(&str, &str, &str, f32, f32); 6] = [
    ("temperature", "Temperature", " °C", -273.0, 100.0),
    ("light", "Light", " lx", 0.0, 40000.0),
    ("pressure", "Air pressure", " hPa", 0.0, 1100.0),
    ("humidity", "Humidity", " %", 0.0, 100.0),
    ("proximity", "Proximity", " cm", 0.0, 10.0),
    ("magnetic-field", "Magnetic field", " µT", -100.0, 100.0),
];

/// What the engine reported when the window opened.
#[derive(Clone, Default)]
struct Values {
    sensors: [f32; SENSORS.len()],
    level: u32,
    charging: bool,
}

#[derive(Default)]
struct Answer {
    values: Option<Values>,
    text: String,
    failed: bool,
    busy: bool,
}

pub enum Request {
    None,
    /// Turn of the device around its three axes in degrees.
    Pose([f32; 3]),
    /// Text for the clipboard of the device.
    Copy(String),
    /// Fetch the clipboard of the device.
    Paste,
}

type Work = Box<dyn FnOnce(&Running) -> Result<String> + Send>;

/// Does the work of this window one after the other and away from it, because it must stay fluid.
pub struct Worker(Sender<Work>);

impl Worker {
    /// The text of the result appears below the page.
    pub fn run(&self, work: impl FnOnce(&Running) -> Result<String> + Send + 'static) {
        let _ = self.0.send(Box::new(work));
    }
}

pub struct Controls {
    pub clipboard: String,
    page: usize,
    number: String,
    message: String,
    signal: u32,
    speed: &'static str,
    finger: u32,
    pose: [f32; 3],
    place: [f64; 3],
    snapshot: String,
    /// The snapshot whose Delete was clicked once.
    doomed: Option<String>,
    values: Values,
    running: Running,
    answer: Arc<Mutex<Answer>>,
    worker: Worker,
    files: Files,
    ports: Ports,
    logs: Option<Logs>,
}

impl Controls {
    pub fn new(ctx: &egui::Context, running: Running, page: usize) -> Self {
        let answer = Arc::<Mutex<Answer>>::default();
        let (commands, received) = channel::<Work>();
        let (slot, device, ctx) = (answer.clone(), running.clone(), ctx.clone());
        // Ends with the window.
        std::thread::spawn(move || {
            slot.lock().unwrap().values = Some(read(&device));
            ctx.request_repaint();
            for work in received {
                slot.lock().unwrap().busy = true;
                ctx.request_repaint();
                let result = work(&device);
                let mut a = slot.lock().unwrap();
                (a.busy, a.failed) = (false, result.is_err());
                a.text = result.unwrap_or_else(|e| format!("{e:#}"));
                drop(a);
                ctx.request_repaint();
            }
        });
        Self {
            clipboard: String::new(),
            page,
            number: "5551234".into(),
            message: String::new(),
            signal: 4,
            speed: "full",
            finger: 1,
            pose: [0.0; 3],
            place: [0.0; 3],
            snapshot: String::new(),
            doomed: None,
            values: Values::default(),
            running,
            answer,
            worker: Worker(commands),
            files: Files::default(),
            ports: Ports::default(),
            logs: None,
        }
    }

    fn run(&self, command: &[&str]) {
        // The console reads line by line, so a line break in a text would start another command.
        let command: Vec<String> = command.iter().map(|w| w.replace(['\r', '\n'], " ")).collect();
        self.worker.run(move |r| {
            engine::emu(r, &command.iter().map(String::as_str).collect::<Vec<_>>()).map(|_| "Done".into())
        });
    }

    /// Returns false when the user closes the window.
    pub fn show(&mut self, ctx: &egui::Context) -> (bool, Request) {
        if let Some(v) = self.answer.lock().unwrap().values.take() {
            self.values = v;
        }
        let window = ViewportBuilder::default()
            .with_title(format!("Extended controls - {}", self.running.name))
            .with_app_id(crate::APP)
            .with_inner_size([680.0, 500.0])
            .with_min_inner_size([520.0, 360.0]);
        ctx.show_viewport_immediate(ViewportId::from_hash_of("controls"), window, |ui, _| {
            let mut request = Request::None;
            egui::Panel::left(Id::unique("pages")).resizable(false).exact_size(140.0).show(ui, |ui| {
                ui.add_space(8.0);
                for (i, name) in PAGES.iter().enumerate() {
                    let entry = Button::selectable(self.page == i, *name).min_size(egui::vec2(124.0, 30.0));
                    if ui.add(entry).clicked() {
                        self.page = i;
                        self.answer.lock().unwrap().text.clear();
                    }
                }
            });
            egui::CentralPanel::default().frame(Frame::new().fill(PANEL).inner_margin(20)).show(ui, |ui| {
                ui.visuals_mut().text_edit_bg_color = Some(CARD);
                ui.heading(PAGES[self.page]);
                ui.add_space(8.0);
                match self.page {
                    0 => self.phone(ui),
                    1 => self.cellular(ui),
                    2 => self.battery(ui),
                    3 => self.fingerprint(ui),
                    4 => request = self.sensors(ui),
                    5 => self.location(ui),
                    6 => self.snapshots(ui),
                    7 => request = self.clipboard(ui),
                    FILES => self.files.show(ui, &self.worker),
                    9 => self.ports.show(ui, &self.worker),
                    _ => return self.log(ui),
                }
                ui.add_space(12.0);
                let a = self.answer.lock().unwrap();
                if a.busy {
                    ui.spinner();
                } else {
                    ui.label(RichText::new(&a.text).color(if a.failed { RED } else { MINT }));
                }
            });
            (!ui.input(|i| i.viewport().close_requested()), request)
        })
    }

    fn log(&mut self, ui: &mut Ui) {
        if self.logs.is_none() {
            match Logs::follow(ui.ctx(), &self.running) {
                Ok(logs) => self.logs = Some(logs),
                Err(e) => {
                    ui.colored_label(RED, format!("{e:#}"));
                }
            }
        }
        if let Some(logs) = &mut self.logs {
            logs.show(ui);
        }
    }

    fn phone(&mut self, ui: &mut Ui) {
        let label = ui.label("Number of the other side");
        ui.text_edit_singleline(&mut self.number).labelled_by(label.id);
        self.number.retain(|c| c.is_ascii_digit() || "+*#".contains(c));
        let number = self.number.clone();
        ui.add_enabled_ui(!number.is_empty(), |ui| {
            ui.horizontal(|ui| {
                for (name, hint, word) in [
                    ("Call the device", "The device rings", "call"),
                    ("Hang up", "End the call with this number", "cancel"),
                    ("Answer", "Take a call that the device made to this number", "accept"),
                    ("Hold", "Put that call on hold", "hold"),
                    ("Busy", "Refuse a call that the device made to this number", "busy"),
                ] {
                    if ui.button(name).on_hover_text(hint).clicked() {
                        self.run(&["gsm", word, &number]);
                    }
                }
            });
            ui.add_space(12.0);
            let label = ui.label("Text message from this number");
            ui.add(TextEdit::multiline(&mut self.message).desired_rows(3)).labelled_by(label.id);
            if ui.add_enabled(!self.message.trim().is_empty(), Button::new("Send to the device")).clicked() {
                self.run(&["sms", "send", &number, &self.message]);
            }
        });
    }

    fn cellular(&mut self, ui: &mut Ui) {
        if released(&ui.add(Slider::new(&mut self.signal, 0..=4).text("Signal strength"))) {
            self.run(&["gsm", "signal-profile", &self.signal.to_string()]);
        }
        ui.label(quiet("Android shows a new strength after up to 15 seconds."));
        ui.add_space(8.0);
        ui.label("Speed of the network");
        ui.horizontal_wrapped(|ui| {
            for (word, name) in [
                ("full", "Full"),
                ("lte", "LTE"),
                ("hsdpa", "HSDPA"),
                ("umts", "UMTS"),
                ("edge", "EDGE"),
                ("gsm", "GSM"),
            ] {
                if ui.radio_value(&mut self.speed, word, name).clicked() {
                    self.run(&["network", "speed", word]);
                }
            }
        });
        ui.add_space(8.0);
        for (title, word) in [("Calls", "voice"), ("Mobile data", "data")] {
            ui.horizontal(|ui| {
                ui.label(title);
                for (state, name) in [("home", "On"), ("roaming", "Roaming"), ("off", "Off")] {
                    if ui.button(name).clicked() {
                        self.run(&["gsm", word, state]);
                    }
                }
            });
        }
    }

    fn battery(&mut self, ui: &mut Ui) {
        if released(&ui.add(Slider::new(&mut self.values.level, 0..=100).suffix(" %").text("Level"))) {
            self.run(&["power", "capacity", &self.values.level.to_string()]);
        }
        if ui.checkbox(&mut self.values.charging, "Charger connected").changed() {
            let (plug, state) = if self.values.charging { ("on", "charging") } else { ("off", "discharging") };
            self.run(&["power", "ac", plug]);
            self.run(&["power", "status", state]);
        }
    }

    fn fingerprint(&mut self, ui: &mut Ui) {
        ui.label(quiet("Add a finger in Android's settings first, and touch the sensor here when it asks."));
        ui.add(Slider::new(&mut self.finger, 1..=10).text("Finger"));
        if ui.button("Touch the sensor").clicked() {
            self.run(&["finger", "touch", &self.finger.to_string()]);
            self.run(&["finger", "remove"]);
        }
    }

    fn sensors(&mut self, ui: &mut Ui) -> Request {
        let mut request = Request::None;
        for (i, (word, name, unit, low, high)) in SENSORS.into_iter().enumerate() {
            let slider = Slider::new(&mut self.values.sensors[i], low..=high).suffix(unit).max_decimals(1).text(name);
            if released(&ui.add(slider)) {
                let value = self.values.sensors[i];
                let value = if word == "magnetic-field" { format!("{value}:0:0") } else { value.to_string() };
                self.run(&["sensor", "set", word, &value]);
            }
        }
        ui.add_space(8.0);
        ui.label("Turn of the device");
        for (i, name) in ["Forward and back", "Left and right", "On the table"].into_iter().enumerate() {
            let slider = Slider::new(&mut self.pose[i], -180.0..=180.0).suffix("°").max_decimals(0).text(name);
            if ui.add(slider).changed() {
                request = Request::Pose(self.pose);
            }
        }
        if ui.button("Upright").clicked() {
            self.pose = [0.0; 3];
            request = Request::Pose(self.pose);
        }
        request
    }

    fn location(&mut self, ui: &mut Ui) {
        ui.label(quiet("The device never learns where you are. It gets only the place you enter here."));
        for (value, name, limit) in self
            .place
            .iter_mut()
            .zip([("Latitude", 90.0), ("Longitude", 180.0), ("Altitude in m", 10000.0)])
            .map(|(v, (n, l))| (v, n, l))
        {
            ui.add(Slider::new(value, -limit..=limit).max_decimals(6).text(name));
        }
        if ui.button("Set the place").clicked() {
            let [latitude, longitude, altitude] = self.place.map(|v| v.to_string());
            self.run(&["geo", "fix", &longitude, &latitude, &altitude]);
        }
    }

    fn snapshots(&mut self, ui: &mut Ui) {
        ui.label(quiet(
            "A snapshot keeps everything on the device at this moment. Loading one drops all changes since.",
        ));
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.snapshot).hint_text("Name").desired_width(200.0));
            let fits = valid_name(&self.snapshot) && self.snapshot != "default_boot";
            if ui.add_enabled(fits, Button::new("Save now")).clicked() {
                self.run(&["avd", "snapshot", "save", &self.snapshot]);
            }
        });
        let found = fs::read_dir(self.running.dir.join("snapshots")).into_iter().flatten().flatten();
        let mut names: Vec<String> = found.filter_map(|e| e.file_name().into_string().ok()).collect();
        // That one belongs to the quick boot.
        names.retain(|n| valid_name(n) && n != "default_boot");
        names.sort();
        for name in names {
            ui.horizontal(|ui| {
                ui.label(&name);
                if ui.button("Load").clicked() {
                    self.run(&["avd", "snapshot", "load", &name]);
                }
                let sure = self.doomed.as_ref() == Some(&name);
                if ui.button(if sure { "Really delete" } else { "Delete" }).clicked() {
                    self.doomed = (!sure).then(|| name.clone());
                    if sure {
                        self.run(&["avd", "snapshot", "delete", &name]);
                    }
                }
            });
        }
    }

    fn clipboard(&mut self, ui: &mut Ui) -> Request {
        ui.label(quiet("Forma never shares your clipboard by itself."));
        ui.add(TextEdit::multiline(&mut self.clipboard).desired_rows(6).desired_width(f32::INFINITY));
        ui.horizontal(|ui| {
            if ui.button("Send to the device").clicked() {
                Request::Copy(self.clipboard.clone())
            } else if ui.button("Get from the device").clicked() {
                Request::Paste
            } else {
                Request::None
            }
        })
        .inner
    }
}

/// A slider sends its value at the end of the move, not hundreds of times on the way.
fn released(r: &egui::Response) -> bool {
    r.drag_stopped() || r.changed() && !r.dragged()
}

pub fn quiet(text: &str) -> RichText {
    RichText::new(text).color(QUIET)
}

fn read(device: &Running) -> Values {
    let ask = |words: &[&str]| engine::emu(device, words).unwrap_or_default();
    let power = ask(&["power", "display"]);
    Values {
        sensors: SENSORS.map(|(word, ..)| first_number(&ask(&["sensor", "get", word]))),
        level: power.lines().find_map(|l| l.strip_prefix("capacity: ")?.trim().parse().ok()).unwrap_or(100),
        charging: power.contains("AC: online"),
    }
}

/// From an answer like `magnetic-field = 0:5.9:-48.4`. Rounded like the sliders, which would otherwise do that and
/// send the result as a change by the user.
fn first_number(answer: &str) -> f32 {
    let value = answer.split_once('=').map_or("", |(_, v)| v.trim());
    let value: f32 = value.split([':', '\n']).next().and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
    (value * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_answers_of_the_engine() {
        assert_eq!(super::first_number("light = 12.5\r\n"), 12.5);
        assert_eq!(super::first_number("pressure = 1013.25\n"), 1013.3);
        assert_eq!(super::first_number("magnetic-field = 0.5:5.9:-48.4\n"), 0.5);
        assert_eq!(super::first_number("KO: unknown"), 0.0);
    }
}

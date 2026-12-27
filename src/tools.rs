//! Pages of the extended controls that work over adb: files and apps, ports, and the log.

use crate::app::{MINT, QUIET, RED};
use crate::controls::{Worker, quiet};
use crate::engine::{self, INBOX, Port, Running};
use anyhow::{Context, Result};
use eframe::egui::{self, Button, Color32, DragValue, RichText, ScrollArea, TextEdit, TextStyle, Ui};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A folder of the device and what is in it.
type Listing = Arc<Mutex<Option<(String, Vec<String>)>>>;

pub struct Files {
    folder: String,
    listing: Listing,
    asked: bool,
}

impl Default for Files {
    fn default() -> Self {
        Self { folder: INBOX.into(), listing: Listing::default(), asked: false }
    }
}

fn read_folder(r: &Running, folder: &str, listing: &Listing) -> Result<()> {
    let found = engine::list_files(r, folder)?;
    *listing.lock().unwrap() = Some((folder.into(), found));
    Ok(())
}

/// The folder above, for example `/sdcard/` for `/sdcard/Download/`.
fn above(folder: &str) -> &str {
    let folder = folder.trim_end_matches('/');
    &folder[..folder.rfind('/').map_or(0, |i| i + 1)]
}

impl Files {
    pub fn show(&mut self, ui: &mut Ui, worker: &Worker) {
        ui.horizontal(|ui| {
            if ui.button("Install APK").on_hover_text("Choose an app file on this computer").clicked() {
                worker.run(|r| match pick_apk() {
                    Some(apk) => engine::install(r, &apk).map(|()| "The app is installed".into()),
                    None => Ok(String::new()),
                });
            }
            let hint = format!("Copies a file from this computer to {INBOX}");
            if ui.button("Send a file").on_hover_text(hint).clicked() {
                let listing = self.listing.clone();
                self.folder = INBOX.into();
                worker.run(move |r| {
                    let Some(file) = rfd::FileDialog::new().pick_file() else { return Ok(String::new()) };
                    engine::push(r, &file)?;
                    read_folder(r, INBOX, &listing)?;
                    Ok(format!("Copied to {INBOX}"))
                });
            }
        });
        ui.label(quiet("You can also drop files on the screen of the device. An APK is installed, others are copied."));
        ui.add_space(8.0);
        let label = ui.label("Folder on the device");
        let mut go = (!std::mem::replace(&mut self.asked, true)).then(|| self.folder.clone());
        ui.horizontal(|ui| {
            let field = ui.add(TextEdit::singleline(&mut self.folder).desired_width(260.0)).labelled_by(label.id);
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Open").clicked() || entered {
                go = Some(format!("{}/", self.folder.trim_end_matches('/')));
            }
            if ui.add_enabled(!above(&self.folder).is_empty(), Button::new("Up")).clicked() {
                go = Some(above(&self.folder).into());
            }
        });
        if let Some((folder, names)) = &*self.listing.lock().unwrap() {
            if names.is_empty() {
                ui.label(quiet("This folder is empty."));
            }
            ScrollArea::vertical().max_height(ui.available_height() - 44.0).show(ui, |ui| {
                for name in names {
                    ui.horizontal(|ui| {
                        let path = format!("{folder}{name}");
                        if name.ends_with('/') {
                            if ui.add(Button::new(RichText::new(name).color(MINT)).frame(false)).clicked() {
                                go = Some(path);
                            }
                            return;
                        }
                        ui.label(name);
                        if ui.small_button("Save").on_hover_text("Copy it to this computer").clicked() {
                            let name = name.clone();
                            worker.run(move |r| save(r, &path, &name));
                        }
                    });
                }
            });
        }
        if let Some(folder) = go {
            self.folder.clone_from(&folder);
            let listing = self.listing.clone();
            worker.run(move |r| read_folder(r, &folder, &listing).map(|()| String::new()));
        }
    }
}

/// Asks for a place and copies a file of the device there.
fn save(r: &Running, path: &str, name: &str) -> Result<String> {
    let Some(to) = rfd::FileDialog::new().set_file_name(name).save_file() else { return Ok(String::new()) };
    engine::adb(r, &["pull", path, to.to_str().context("The file name is not readable")?])?;
    Ok(format!("Saved {}", to.display()))
}

pub fn pick_apk() -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().add_filter("Android app", &["apk"]).pick_file()
}

pub struct Ports {
    port: Port,
    open: Arc<Mutex<Option<Vec<Port>>>>,
    asked: bool,
}

impl Default for Ports {
    fn default() -> Self {
        Self { port: Port { back: false, computer: 8080, device: 8080 }, open: Arc::default(), asked: false }
    }
}

impl Ports {
    /// Does `change`, then reads the list again.
    fn change(&self, worker: &Worker, change: impl FnOnce(&Running) -> Result<()> + Send + 'static) {
        let open = self.open.clone();
        worker.run(move |r| {
            change(r)?;
            *open.lock().unwrap() = Some(Port::all(r)?);
            Ok(String::new())
        });
    }

    pub fn show(&mut self, ui: &mut Ui, worker: &Worker) {
        if !std::mem::replace(&mut self.asked, true) {
            self.change(worker, |_| Ok(()));
        }
        ui.radio_value(&mut self.port.back, false, "This computer reaches a server on the device");
        ui.radio_value(&mut self.port.back, true, "The device reaches a server on this computer");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            for (name, port) in
                [("Port on this computer", &mut self.port.computer), ("Port on the device", &mut self.port.device)]
            {
                let label = ui.label(name);
                ui.add(DragValue::new(port).range(1..=u16::MAX)).labelled_by(label.id);
            }
            if ui.button("Open").clicked() {
                let port = self.port.clone();
                self.change(worker, move |r| port.open(r));
            }
        });
        ui.label(quiet("Ports stay open until the device stops."));
        ui.add_space(12.0);
        let open = self.open.lock().unwrap().clone().unwrap_or_default();
        for port in open {
            ui.horizontal(|ui| {
                let (from, to) = if port.back {
                    (format!("Device {}", port.device), format!("this computer {}", port.computer))
                } else {
                    (format!("This computer {}", port.computer), format!("device {}", port.device))
                };
                ui.label(format!("{from} to {to}"));
                if ui.small_button("Close").clicked() {
                    self.change(worker, move |r| port.close(r));
                }
            });
        }
    }
}

const LINES: usize = 5000;
const LEVELS: [(char, &str); 5] = [('V', "All"), ('D', "Debug"), ('I', "Info"), ('W', "Warnings"), ('E', "Errors")];

/// Follows the log of Android as long as it lives.
pub struct Logs {
    lines: Arc<Mutex<VecDeque<String>>>,
    adb: Child,
    words: String,
    level: usize,
    /// The lines at the moment of the pause.
    paused: Option<VecDeque<String>>,
}

impl Logs {
    pub fn follow(ctx: &egui::Context, r: &Running) -> Result<Self> {
        let mut command = engine::adb_command(r, &["logcat", "-v", "threadtime", "-T", "500"])?;
        let mut adb = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut reader = BufReader::new(adb.stdout.take().context("adb has no output")?);
        let lines = Arc::<Mutex<VecDeque<String>>>::default();
        let (slot, ctx) = (lines.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let mut all = slot.lock().unwrap();
                if all.len() == LINES {
                    all.pop_front();
                }
                all.push_back(String::from_utf8_lossy(&line).trim_end().to_string());
                line.clear();
                ctx.request_repaint_after(Duration::from_millis(150));
            }
            slot.lock().unwrap().push_back("The log ended. Open this window again to continue.".into());
            ctx.request_repaint();
        });
        Ok(Self { lines, adb, words: String::new(), level: 0, paused: None })
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let mut copy = false;
        ui.horizontal(|ui| {
            let label = ui.label("Filter");
            let field = TextEdit::singleline(&mut self.words).hint_text("App, tag or text").desired_width(170.0);
            ui.add(field).labelled_by(label.id);
            egui::ComboBox::from_id_salt("level").width(90.0).selected_text(LEVELS[self.level].1).show_ui(ui, |ui| {
                for (i, (_, name)) in LEVELS.iter().enumerate() {
                    ui.selectable_value(&mut self.level, i, *name);
                }
            });
            if ui.button(if self.paused.is_some() { "Continue" } else { "Pause" }).clicked() {
                self.paused = if self.paused.is_some() { None } else { Some(self.lines.lock().unwrap().clone()) };
            }
            if ui.button("Clear").clicked() {
                self.lines.lock().unwrap().clear();
                self.paused = None;
            }
            copy = ui.button("Copy").on_hover_text("Copy the lines that you see here").clicked();
        });
        ui.add_space(6.0);
        let lines = self.lines.lock().unwrap();
        let words = self.words.trim().to_lowercase();
        let all = self.paused.as_ref().unwrap_or(&lines);
        let shown: Vec<&String> = all.iter().filter(|l| fits(l, LEVELS[self.level].0, &words)).collect();
        if copy {
            ui.ctx().copy_text(shown.iter().map(|l| format!("{l}\n")).collect());
        }
        if shown.is_empty() {
            ui.label(quiet("No line fits."));
        }
        let height = ui.text_style_height(&TextStyle::Monospace);
        ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show_rows(ui, height, shown.len(), |ui, rows| {
            for line in &shown[rows] {
                let color = match level(line) {
                    Some('E' | 'F') => RED,
                    Some('W') => Color32::from_rgb(0xFF, 0xD1, 0x80),
                    Some('V' | 'D') => QUIET,
                    _ => ui.visuals().text_color(),
                };
                ui.add(egui::Label::new(RichText::new(line.as_str()).monospace().color(color)).extend());
            }
        });
    }
}

impl Drop for Logs {
    fn drop(&mut self) {
        let _ = self.adb.kill();
        let _ = self.adb.wait();
    }
}

/// From a line like `12-27 10:00:00.000  1234  1250 I ActivityManager: text`.
fn level(line: &str) -> Option<char> {
    let word = line.split_whitespace().nth(4)?;
    word.chars().next().filter(|c| word.len() == 1 && "VDIWEF".contains(*c))
}

/// Lines without a level, for example the start of a buffer, show only while everything shows.
fn fits(line: &str, least: char, words: &str) -> bool {
    const ORDER: &str = "VDIWEF";
    let high = least == 'V' || level(line).is_some_and(|l| ORDER.find(l) >= ORDER.find(least));
    high && (words.is_empty() || line.to_lowercase().contains(words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_the_log() {
        let line = "12-27 10:00:00.000  1234  1250 W ActivityManager: Slow start";
        assert_eq!(level(line), Some('W'));
        assert!(fits(line, 'I', "activitym") && fits(line, 'W', "") && !fits(line, 'E', "") && !fits(line, 'V', "x9"));
        assert!(fits("--------- beginning of main", 'V', "") && !fits("--------- beginning of main", 'D', ""));
    }

    #[test]
    fn goes_up_to_the_root() {
        assert_eq!(above("/sdcard/Download/"), "/sdcard/");
        assert_eq!((above("/sdcard"), above("/")), ("/", ""));
    }
}

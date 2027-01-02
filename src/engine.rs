//! Starts Google's emulator engine without its window and controls it over gRPC.

use crate::download::human;
use crate::store::{Device, Store, read_ini, valid_name};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tonic::metadata::MetadataValue;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;
use tonic::{Request, Status};

pub mod api {
    #![allow(clippy::all)]
    tonic::include_proto!("android.emulation.control");
}
use api::emulator_controller_client::EmulatorControllerClient;
use api::keyboard_event::KeyEventType;
use api::vm_run_state::RunState;

pub struct Layout {
    pub name: &'static str,
    /// The engine's display mode.
    mode: i32,
    pub width: i32,
    pub height: i32,
    density: i32,
    /// A smaller area that Android uses inside that mode.
    area: Option<&'static str>,
}

const fn layout(name: &'static str, mode: i32, width: i32, height: i32, density: i32) -> Layout {
    Layout { name, mode, width, height, density, area: None }
}

/// Engine 37.3 ignores the desktop mode it still lists, so Desktop is the tablet mode with a 16:9 area.
pub const LAYOUTS: [Layout; 4] = [
    layout("Phone", 0, 1080, 2400, 420),
    layout("Foldable", 1, 2208, 1840, 420),
    layout("Tablet", 2, 1920, 1200, 240),
    Layout { area: Some("1920x1080"), ..layout("Desktop", 2, 1920, 1200, 160) },
];

pub fn layout_number(name: &str) -> Result<usize> {
    LAYOUTS.iter().position(|l| l.name.eq_ignore_ascii_case(name)).context("Use phone, foldable, tablet or desktop")
}

/// A device that runs now, as the engine itself announces it to programs of the same user.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub name: String,
    pub serial: String,
    pid: u32,
    grpc_port: u16,
    token: String,
    /// Folder of the device.
    pub dir: PathBuf,
    /// The snapshot it started from.
    begin: String,
    /// Whether a stop keeps what runs on it.
    saves: bool,
}

/// Between a device and the port of a throwaway copy of it, as in `phone~5556`. No name of a device contains it.
const COPY: char = '~';

/// The device behind a name, and the port if the name means a copy.
pub fn split_copy(name: &str) -> (&str, Option<u16>) {
    match name.split_once(COPY) {
        Some((device, port)) => (device, Some(port.parse().unwrap_or(0))),
        None => (name, None),
    }
}

/// Chooses the name of a new copy. Its port stays reserved as long as the file lives, so keep it until the start.
pub fn new_copy(store: &Store, device: &str) -> Result<(String, File)> {
    store.device(device)?;
    // Google's ports for emulators. adb uses the odd one after each.
    for port in (5556..=5682u16).step_by(2) {
        let lock = File::create(store.avd_home().join(format!("port-{port}.lock")))?;
        let free = |p: u16| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok();
        if lock.try_lock().is_ok() && [port, port + 1, port + GRPC].into_iter().all(free) {
            return Ok((format!("{device}{COPY}{port}"), lock));
        }
    }
    bail!("Too many devices are running")
}

/// Whether the user allows `more` copies of a device beside those that run, and whether the memory is enough. The user
/// alone changes the limit, in Settings.
pub fn allow_copies(store: &Store, device: &str, more: usize) -> Result<()> {
    let run = running(&store.devices()).iter().filter(|r| r.is_copy()).count();
    copies_fit(store.settings.copies, store.settings.max_copies, run, more)?;
    // The engine notes there what Android really gets, which can be more than the device asks for.
    let known = store.device(device).ok().and_then(|d| {
        read_ini(&d.dir.join("hardware-qemu.ini")).get("hw.ramSize")?.trim_end_matches(['M', 'm']).parse().ok()
    });
    memory_fits(free_memory(), known.unwrap_or(4096), more)
}

/// What the engine itself takes beside the memory of Android, in MB. Measured with Android 17: 1.1 to 1.2 GB.
const ENGINE_MEMORY: u64 = 1200;

/// All in MB. An unknown amount of free memory stops nothing.
fn memory_fits(free: Option<u64>, android: u64, more: usize) -> Result<()> {
    let need = (android + ENGINE_MEMORY) * more as u64;
    match free.filter(|f| *f < need) {
        Some(free) => bail!(
            "Not enough memory: {} for {more} more throwaway copies, but only {} are free. Reset a copy that runs \
             instead, or stop one",
            human(need << 20),
            human(free << 20)
        ),
        None => Ok(()),
    }
}

/// Memory that programs can still get without swapping, in MB.
#[cfg(not(windows))]
fn free_memory() -> Option<u64> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?;
    line.split_whitespace().next()?.parse::<u64>().ok().map(|kb| kb / 1024)
}

#[cfg(windows)]
fn free_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the structure is plain numbers, and Windows needs its size in the first field.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut status) != 0).then_some(status.ullAvailPhys >> 20)
    }
}

/// Stops the processor of a copy. It keeps its memory, which the system can then move out more easily.
pub fn pause(r: &Running) -> Result<()> {
    if !r.is_copy() {
        bail!("Only a throwaway copy can pause");
    }
    wait_on(async { Control::connect(r).await?.set_state(RunState::Paused).await })
}

/// Continues a paused copy. Does nothing to any other device.
pub fn wake(r: &Running) -> Result<()> {
    if r.is_copy() && wait_on(async { Control::connect(r).await?.wake().await })? {
        wait_for_adb(r)?;
    }
    Ok(())
}

/// Takes a copy back to the moment where it began. The engine loads no snapshot into a running copy, so this starts it
/// again under the same name. A window of the copy closes.
pub fn reset(r: &Running) -> Result<()> {
    if !r.is_copy() {
        bail!("Only a throwaway copy can be reset. On a device load a snapshot");
    }
    if r.begin.is_empty() {
        bail!("{} began with a fresh boot, so there is no moment to go back to. Stop it and start a new copy", r.name);
    }
    let store = Store::open()?;
    wake(r)?;
    let setup = Setup::read(r)?;
    stop(r)?;
    let r = &start(&store, &r.name, true, &["-snapshot".into(), r.begin.clone()])?;
    setup.apply(r)
}

/// What the engine forgets at each stop: it always starts as a phone without ports.
#[derive(Default, Serialize, Deserialize)]
struct Setup {
    layout: usize,
    /// Only those from the device to the computer. adb keeps no others for a device that is gone.
    ports: Vec<(u16, u16)>,
}

impl Setup {
    fn read(r: &Running) -> Result<Self> {
        let layout = wait_on(async { Control::connect(r).await?.layout().await })?;
        let ports = Port::all(r)?.iter().filter(|p| p.back).map(|p| (p.computer, p.device)).collect();
        Ok(Self { layout, ports })
    }

    fn apply(&self, r: &Running) -> Result<()> {
        wait_for_boot(r)?;
        again(r, || {
            set_layout(r, self.layout)?;
            let open = Port::all(r)?;
            let ports = self.ports.iter().map(|&(computer, device)| Port { back: true, computer, device });
            ports.filter(|p| !open.contains(p)).try_for_each(|p| p.open(r))
        })
    }
}

/// Exists while a device sleeps, with its `Setup`.
fn sleep_note(store: &Store, name: &str) -> PathBuf {
    store.avd_home().join(format!("{name}.asleep"))
}

/// Whether Forma stopped the device because nobody used it.
pub fn asleep(store: &Store, name: &str) -> bool {
    sleep_note(store, name).exists()
}

/// Frees what a device takes until somebody needs it: saves its state and stops it. A copy has no state of its own
/// to save, so it pauses and keeps its memory.
pub fn sleep(store: &Store, r: &Running) -> Result<()> {
    if r.is_copy() {
        return pause(r);
    }
    let note = sleep_note(store, &r.name);
    fs::write(&note, serde_json::to_string(&Setup::read(r)?)?)?;
    let result = stop(r);
    if result.is_err() {
        let _ = fs::remove_file(note);
    }
    result
}

/// The running device; one that sleeps continues first.
pub fn awake(store: &Store, name: &str, headless: bool) -> Result<Running> {
    let Ok(note) = fs::read_to_string(sleep_note(store, name)) else {
        let r = find(store, name)?;
        wake(&r)?;
        return Ok(r);
    };
    let r = start(store, name, headless, &[])?;
    // A damaged note costs the layout, not the device.
    serde_json::from_str::<Setup>(&note).unwrap_or_default().apply(&r)?;
    Ok(r)
}

/// Finds out whether somebody uses a device. Work of Android counts too, so a test over adb keeps it awake.
pub struct Idle {
    used: Instant,
    last: Option<(f64, f64)>,
}

impl Idle {
    /// How often to ask. Shorter times would take single jobs of Android for use.
    pub const EVERY: Duration = Duration::from_secs(60);

    pub fn new() -> Self {
        Self { used: Instant::now(), last: None }
    }

    /// True if the device can go to sleep. `touched` is the last time Forma itself passed something to it.
    pub fn over(&mut self, r: &Running, touched: Instant, limit: Duration) -> bool {
        // A device that would lose its state stays awake, and a paused copy rests already.
        let rests = r.is_copy() && wait_on(async { Control::connect(r).await?.paused().await }).unwrap_or(true);
        if !(r.saves || r.is_copy()) || rests || r.recording() {
            *self = Self::new();
            return false;
        }
        self.quiet(processor(r).ok());
        self.used.max(touched).elapsed() >= limit
    }

    /// Without two answers from Android nothing is known, which counts as use.
    fn quiet(&mut self, now: Option<(f64, f64)>) {
        let last = std::mem::replace(&mut self.last, now);
        if !last.zip(now).is_some_and(|(a, b)| b.1 > a.1 && (b.0 - a.0) / (b.1 - a.1) < QUIET_CORES) {
            self.used = Instant::now();
        }
    }
}

/// adb can lose the device once more, some seconds after a snapshot was loaded. `work` must bear a repetition.
pub fn again(r: &Running, work: impl Fn() -> Result<()>) -> Result<()> {
    for _ in 0..3 {
        if work().is_ok() {
            return Ok(());
        }
        wait_for_adb(r)?;
    }
    work()
}

fn copies_fit(on: bool, most: usize, run: usize, more: usize) -> Result<()> {
    if !on {
        bail!("Throwaway copies are turned off. Only the user can turn them on, in Forma under Settings");
    }
    if run + more > most {
        bail!(
            "At most {most} throwaway copies may run at once, and {run} run now. The user can change this in Settings"
        );
    }
    Ok(())
}

/// Distance from the port of a device to its control port, where Forma chooses both.
const GRPC: u16 = 3000;

impl Running {
    /// A crashed engine leaves its file behind, so the process counts too.
    pub fn alive(&self) -> bool {
        announce_dir().is_some_and(|d| d.join(format!("pid_{}.ini", self.pid)).exists()) && process_runs(self.pid)
    }
}

#[cfg(not(windows))]
fn process_runs(pid: u32) -> bool {
    !cfg!(target_os = "linux") || Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(windows)]
fn process_runs(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: the handle is checked, used only here and closed once.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let runs = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        runs
    }
}

/// The engine writes a recording into the device folder; `NOTE` holds the place where it belongs at the end.
const VIDEO: &str = "forma-recording.webm";
const NOTE: &str = "forma-recording.txt";

impl Running {
    pub fn is_copy(&self) -> bool {
        self.name.contains(COPY)
    }

    pub fn recording(&self) -> bool {
        // The note is in the folder of the device, which a copy only borrows.
        !self.is_copy() && self.dir.join(NOTE).exists()
    }

    /// Records the screen with its sound as WebM until `finish_recording`, or until the device stops.
    pub fn record(&self, to: &Path) -> Result<()> {
        if self.is_copy() {
            bail!("A throwaway copy cannot record. Take screenshots, or start the device itself");
        }
        if self.recording() {
            bail!("{} is already recording", self.name);
        }
        let video = self.dir.join(VIDEO);
        // The console reads a backslash as an escape.
        let place = video.to_str().map(|p| if cfg!(windows) { p.replace('\\', "/") } else { p.into() });
        let place = place.filter(|p| !p.contains(char::is_whitespace));
        let place =
            &place.context("The engine cannot record while the folder of the device has a space in its name")?;
        let to = std::path::absolute(to)?;
        if !to.parent().is_some_and(Path::is_dir) {
            bail!("There is no folder for {}", to.display());
        }
        // Without a limit the engine stops after three minutes. Four hours is the most it takes.
        emu(self, &["screenrecord", "start", "--time-limit", "14400", place])?;
        Ok(fs::write(self.dir.join(NOTE), to.to_str().context("The file name is not readable")?)?)
    }

    /// Returns where the video is, or nothing when none was recorded.
    pub fn finish_recording(&self) -> Result<Option<PathBuf>> {
        if !self.recording() {
            return Ok(None);
        }
        // It refuses when the time limit has already ended the recording; the video is there all the same.
        adb(self, &["emu", "screenrecord", "stop"])?;
        deliver(&self.dir)
    }
}

/// A command for the engine's console, for example `gsm call 5551234`. Returns its answer.
pub fn emu(r: &Running, args: &[&str]) -> Result<String> {
    let answer = String::from_utf8_lossy(&adb(r, &[&["emu"], args].concat())?).into_owned();
    // The console reports an error as text, not as an exit code.
    match answer.lines().find_map(|l| l.strip_prefix("KO")) {
        Some(error) => bail!("The engine refused: {}", error.trim_start_matches(':').trim()),
        None => Ok(answer),
    }
}

/// The snapshot of the quick boot.
pub const QUICK: &str = "default_boot";

/// What the console calls the speeds of the network, and their names.
pub const SPEEDS: [(&str, &str); 6] =
    [("full", "Full"), ("lte", "LTE"), ("hsdpa", "HSDPA"), ("umts", "UMTS"), ("edge", "EDGE"), ("gsm", "GSM")];

/// Flight mode is the only switch that covers mobile data and Wi-Fi without root.
pub fn set_online(r: &Running, online: bool) -> Result<()> {
    adb(r, &["shell", "cmd", "connectivity", "airplane-mode", if online { "disable" } else { "enable" }]).map(drop)
}

pub fn set_place(r: &Running, latitude: f64, longitude: f64, altitude: f64) -> Result<()> {
    // The console wants the longitude first.
    let [longitude, latitude, altitude] = [longitude, latitude, altitude].map(|v| v.to_string());
    emu(r, &["geo", "fix", &longitude, &latitude, &altitude]).map(drop)
}

/// Processor time of Android since its boot: used, and used plus idle of one core. Read inside Android, so it is the
/// same on every system.
fn processor(r: &Running) -> Result<(f64, f64)> {
    read_processor(&String::from_utf8_lossy(&adb(r, &["shell", "cat /proc/stat"])?))
}

fn read_processor(stat: &str) -> Result<(f64, f64)> {
    let cores = stat.lines().filter(|l| l.starts_with("cpu") && !l.starts_with("cpu ")).count().max(1);
    let line =
        stat.lines().find_map(|l| l.strip_prefix("cpu ")).context("Android does not report its processor use")?;
    // user nice system idle iowait irq softirq steal; the guest times after them are part of user already.
    let times: Vec<f64> = line.split_whitespace().take(8).filter_map(|t| t.parse().ok()).collect();
    if times.len() < 5 {
        bail!("Android does not report its processor use");
    }
    let all: f64 = times.iter().sum();
    Ok((all - times[3] - times[4], all / cores as f64))
}

/// Android at rest uses 0.1 to 0.3 cores, and 4 or more in the minute after a first boot. Measured with Android 17.
const QUIET_CORES: f64 = 0.5;

/// Waits until Android has finished the work after a boot. A snapshot from the middle of it can hold a disk that does
/// not fit the memory, and every copy of it would repeat that work.
pub fn settle(r: &Running) -> Result<()> {
    let (began, mut last) = (Instant::now(), processor(r)?);
    // shortcut: an app that never rests is saved as it is after 4 minutes, better if snapshots could be checked.
    while began.elapsed() < Duration::from_secs(240) {
        std::thread::sleep(Duration::from_secs(10));
        let now = processor(r)?;
        if (now.0 - last.0) / (now.1 - last.1).max(1.0) < QUIET_CORES {
            break;
        }
        last = now;
    }
    Ok(())
}

/// Goes back to a snapshot and waits until adb reaches the device again, because its connection breaks.
pub fn load_snapshot(r: &Running, name: &str) -> Result<()> {
    emu(r, &["avd", "snapshot", "load", name])?;
    // The break itself comes a moment after the answer.
    std::thread::sleep(Duration::from_millis(500));
    wait_for_adb(r)
}

/// Waits until Android answers adb and can install apps. On a first boot the connection breaks once more after the
/// engine has reported the end of the boot, so one answer is not enough.
pub fn wait_for_adb(r: &Running) -> Result<()> {
    let began = Instant::now();
    let mut answers = 0;
    while answers < 2 {
        match adb(r, &["shell", "pm path android"]) {
            Ok(_) => answers += 1,
            Err(e) if began.elapsed() > Duration::from_secs(60) => return Err(e),
            Err(_) => answers = 0,
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(())
}

impl Running {
    /// The named snapshots of the user, without the one of the quick boot.
    pub fn snapshots(&self) -> Vec<String> {
        snapshots(&self.dir)
    }
}

pub fn snapshots(device: &Path) -> Vec<String> {
    let found = fs::read_dir(device.join("snapshots")).into_iter().flatten().flatten();
    let mut names: Vec<String> = found.filter_map(|e| e.file_name().into_string().ok()).collect();
    names.retain(|n| valid_name(n) && n != QUICK);
    names.sort();
    names
}

/// The engine boots fresh when a snapshot is missing, so a wrong name would go unnoticed.
pub fn check_snapshot(store: &Store, device: &str, options: &[String]) -> Result<()> {
    let name = options.iter().position(|o| o == "-snapshot").and_then(|at| options.get(at + 1));
    let known = snapshots(&store.device(device)?.dir);
    match name.filter(|n| !known.contains(n)) {
        Some(n) => bail!("{device} has no snapshot {n}. There are: {}", known.join(", ")),
        None => Ok(()),
    }
}

/// Moves a recording to its place.
fn deliver(dir: &Path) -> Result<Option<PathBuf>> {
    let (video, note) = (dir.join(VIDEO), dir.join(NOTE));
    let Ok(to) = fs::read_to_string(&note).map(PathBuf::from) else { return Ok(None) };
    // The place may be on another drive, where a rename is not possible.
    if fs::rename(&video, &to).is_err() {
        fs::copy(&video, &to).with_context(|| format!("The video stays in {}", video.display()))?;
        fs::remove_file(&video)?;
    }
    fs::remove_file(note)?;
    Ok(Some(to))
}

fn announce_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Temp/avd/running"))
    } else {
        Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("avd/running"))
    }
}

/// The engine then writes all changes into temporary files, so several can run from one device.
const READ_ONLY: &str = "-read-only";

/// Running devices that belong to this Forma setup, and their copies.
pub fn running(devices: &[Device]) -> Vec<Running> {
    let files = announce_dir().and_then(|d| fs::read_dir(d).ok());
    files
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let path = e.ok()?.path();
            let pid: u32 = path.file_stem()?.to_str()?.strip_prefix("pid_")?.parse().ok()?;
            let ini = read_ini(&path);
            let name = ini.get("avd.id").or(ini.get("avd.name"))?;
            let ours = |d: &&Device| &d.name == name && ini.get("avd.dir").is_some_and(|p| d.dir == Path::new(p));
            let device = devices.iter().find(ours)?;
            let port = ini.get("port.serial")?;
            let words: Vec<String> =
                ini.get("cmdline")?.split_whitespace().map(|w| w.trim_matches('"').to_string()).collect();
            let copy = words.iter().any(|w| w == READ_ONLY);
            Some(Running {
                name: if copy { format!("{name}{COPY}{port}") } else { name.clone() },
                serial: format!("emulator-{port}"),
                pid,
                grpc_port: ini.get("grpc.port")?.parse().ok()?,
                token: ini.get("grpc.token")?.clone(),
                dir: device.dir.clone(),
                begin: begin(&words).into(),
                saves: !copy && !words.iter().any(|w| w == "-no-snapshot" || w == "-no-snapshot-save"),
            })
        })
        .filter(Running::alive)
        .collect()
}

/// The snapshot that these options start from; empty for a fresh boot.
fn begin(options: &[String]) -> &str {
    if options.iter().any(|o| o == "-no-snapshot-load" || o == "-no-snapshot") {
        return "";
    }
    options.iter().position(|o| o == "-snapshot").and_then(|at| options.get(at + 1)).map_or(QUICK, String::as_str)
}

pub fn copies<'a>(running: &'a [Running], device: &'a str) -> impl Iterator<Item = &'a Running> {
    running.iter().filter(move |r| r.is_copy() && split_copy(&r.name).0 == device)
}

/// A copy reads the files of its device all the time, so nothing else may change them.
fn check_copies(store: &Store, device: &str) -> Result<()> {
    match copies(&running(&store.devices()), device).count() {
        0 => Ok(()),
        n => bail!("{n} throwaway copies of {device} are running. Stop them first"),
    }
}

/// Name inside the disk images for the state of the device before the first copy, and the note that it is there.
const KEPT: &str = "forma-kept";

fn disk_images(
    sdk: &Path,
    device: &Path,
    work: impl Fn(&dyn Fn(&[&str]) -> Result<String>) -> Result<()>,
) -> Result<()> {
    let tool = sdk.join("emulator").join(if cfg!(windows) { "qemu-img.exe" } else { "qemu-img" });
    for file in
        fs::read_dir(device)?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "qcow2"))
    {
        work(&|args| {
            let out = quiet(Command::new(&tool).arg("snapshot").args(args).arg(&file)).output()?;
            if !out.status.success() {
                bail!("{}: {}", file.display(), String::from_utf8_lossy(&out.stderr).trim());
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        })?;
    }
    Ok(())
}

fn has_kept(list: &str) -> bool {
    list.lines().any(|l| l.split_whitespace().nth(1) == Some(KEPT))
}

/// Even a read-only engine sets the disks of the device back to the snapshot it loads. Their real state is kept
/// before that, or a cold boot of the device would later miss everything written since the snapshot.
fn keep_disks(store: &Store, device: &Device) -> Result<()> {
    let note = device.dir.join(KEPT);
    disk_images(&store.sdk_dir(), &device.dir, |image| {
        if has_kept(&image(&["-l"])?) {
            image(&["-d", KEPT])?;
        }
        image(&["-c", KEPT]).map(drop)
    })
    .context("The state of the device could not be kept")?;
    Ok(fs::write(note, "")?)
}

/// Undoes what copies did to the disks. Only while neither the device nor a copy runs.
fn restore_disks(store: &Store, device: &Device) -> Result<()> {
    let note = device.dir.join(KEPT);
    if !note.exists() {
        return Ok(());
    }
    disk_images(&store.sdk_dir(), &device.dir, |image| {
        if has_kept(&image(&["-l"])?) {
            image(&["-a", KEPT])?;
            image(&["-d", KEPT])?;
        }
        Ok(())
    })
    .context("The state from before the copies could not be restored")?;
    Ok(fs::remove_file(note)?)
}

/// Waits until a copy has read its snapshot. Two engines that do this on the same disks at once can crash.
fn wait_for_load(log: &Path) {
    let began = Instant::now();
    let done =
        |l: String| ["loaded snapshot", "Failed to load snapshot", "Boot completed"].iter().any(|w| l.contains(w));
    while !fs::read_to_string(log).is_ok_and(done) && began.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn find(store: &Store, name: &str) -> Result<Running> {
    store.device(split_copy(name).0)?;
    running(&store.devices()).into_iter().find(|r| r.name == name).with_context(|| format!("{name} is not running"))
}

/// The engine with the folders of this Forma setup, without any option yet.
pub fn command(store: &Store) -> Result<Command> {
    let sdk = store.sdk_dir();
    let exe = sdk.join("emulator").join(if cfg!(windows) { "emulator.exe" } else { "emulator" });
    if !exe.is_file() {
        bail!("The emulator engine is not installed. Download an Android version first");
    }
    let mut command = Command::new(exe);
    command.env("ANDROID_HOME", &sdk).env("ANDROID_SDK_ROOT", &sdk).env("ANDROID_AVD_HOME", store.avd_home());
    Ok(command)
}

fn start_lock(store: &Store, name: &str) -> PathBuf {
    store.avd_home().join(format!("{name}.start"))
}

/// Decides which device an AI agent gets when it asks for `name`. While copies are off it is the one that runs already,
/// if any. Keep the file until the device runs, so that two agents never start two devices at the same moment.
pub fn claim(store: &Store, name: &str) -> Result<(File, Option<Running>)> {
    let turn = File::create(store.avd_home().join("agents.lock"))?;
    if store.settings.copies {
        return Ok((turn, None));
    }
    let (devices, began) = (store.devices(), Instant::now());
    loop {
        // Before the look at the devices, or one that starts in between would be missed.
        let starting = devices.iter().any(|d| d.name != name && is_starting(store, &d.name));
        let free = turn.try_lock().is_ok() && !starting;
        let mut all = running(&devices);
        // One that stops is no use to anybody.
        all.retain(|r| !stop_began(&store.log_file(&r.name)));
        let same = all.iter().any(|r| r.name == name);
        let other = instead(all, name);
        // Whoever started it may still open its window. `apply_environment` takes minutes, so do not wait for its end.
        if free || (same || other.is_some()) && began.elapsed() > Duration::from_secs(5) {
            return Ok((turn, other));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The running device to use in place of `name`; nothing if `name` itself runs or no device does.
fn instead(running: Vec<Running>, name: &str) -> Option<Running> {
    if running.iter().any(|r| r.name == name) {
        return None;
    }
    running.into_iter().min_by(|a, b| a.serial.cmp(&b.serial))
}

fn is_starting(store: &Store, name: &str) -> bool {
    let lock = File::open(start_lock(store, name));
    lock.is_ok_and(|f| matches!(f.try_lock_shared(), Err(fs::TryLockError::WouldBlock)))
}

/// Keeps a device from starting as long as the result lives. Fails while it starts or runs.
pub fn hold(store: &Store, name: &str) -> Result<File> {
    let lock = File::create(start_lock(store, name))?;
    if lock.try_lock().is_err() || find(store, name).is_ok() {
        bail!("{name} is in use. Stop it first");
    }
    check_copies(store, name)?;
    Ok(lock)
}

/// Windows opens a console window for each program without this.
pub fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, CREATE_NO_WINDOW);
    command
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// For a program that lives on when Forma ends or its terminal closes.
pub fn detach(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    quiet(command)
}

/// Set to end a start that still waits for the engine.
pub static GIVE_UP: AtomicBool = AtomicBool::new(false);

/// The port that the user chose, unless the control port is chosen too.
fn own_port(options: &[String]) -> Option<u32> {
    let at = options.iter().position(|o| o == "-port" || o == "-ports")?;
    let port = options.get(at + 1)?.split(',').next()?.parse().ok()?;
    (!options.iter().any(|o| o == "-grpc")).then_some(port)
}

/// Starts a device and waits until the engine answers. Android itself still boots after that.
/// `options` go to the engine as they are. A name from `new_copy` starts a throwaway copy.
pub fn start(store: &Store, name: &str, headless: bool, options: &[String]) -> Result<Running> {
    let (base, copy) = split_copy(name);
    store.device(base)?;
    // One engine per device: a second start waits here and then finds the device running.
    let lock = File::create(start_lock(store, base))?;
    lock.lock().context("Cannot lock the device")?;
    if let Ok(r) = find(store, name) {
        // One that stops may still be saving.
        if !stop_began(&store.log_file(name)) {
            wake(&r)?;
            return Ok(r);
        }
        wait_for_end(&r)?;
    }
    // One copy after the other, also of different devices, or two could take the last free place.
    let _place = match copy {
        Some(_) => {
            let place = File::create(store.avd_home().join("copies.lock"))?;
            place.lock().context("Cannot lock the copies")?;
            allow_copies(store, base, 1)?;
            Some(place)
        }
        None => None,
    };
    if copy.is_none() {
        check_copies(store, name)?;
    } else if find(store, base).is_ok() {
        bail!("{base} itself is running. Stop it first, then start copies of it");
    }
    // Read after the lock, because the device may have moved before it.
    let device = store.device(base)?;
    store.check_start(&device)?;
    let begin = begin(options);
    let others = running(&store.devices());
    match copies(&others, base).next() {
        // The engine crashes when it has to set the disks to another snapshot below a running copy.
        Some(other) if other.begin != begin => {
            let place = if other.begin.is_empty() { "a fresh boot" } else { &other.begin };
            bail!("Copies that run together must begin at the same point. {} began at {place}", other.name);
        }
        Some(_) => {}
        None => {
            restore_disks(store, &device)?;
            if copy.is_some() {
                keep_disks(store, &device)?;
            }
        }
    }
    store.add_modem(&device)?;
    let mut command = command(store)?;
    // The engine refuses a folder without these two.
    for d in ["platforms", "platform-tools"] {
        fs::create_dir_all(store.sdk_dir().join(d))?;
    }
    // After a crash a recording can be left over.
    let _ = deliver(&device.dir);
    let save = copy.is_some() || store.settings.save_state;
    if !save {
        store.forget_state(&device)?;
    }
    let log = store.log_file(name);
    let out = File::create(&log)?;
    // Without its window code the engine cannot change the layout, so it is loaded but stays hidden.
    let window = if !has_screen() { "-no-window" } else { "-qt-hide-window" };
    command
        .args(["-avd", base, window, "-grpc-use-token", "-no-metrics", "-no-boot-anim"])
        .args(["-crash-report-mode", "never"])
        .args((!save).then_some("-no-snapshot"))
        .args(options)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);
    if let Some(port) = copy {
        command.args([READ_ONLY, "-port", &port.to_string(), "-grpc", &(port + GRPC).to_string()]);
    }
    // With an own port and nothing else the engine opens no control server, and Forma would wait forever.
    if let Some(port) = own_port(options) {
        command.args(["-grpc", &(port + u32::from(GRPC)).to_string()]);
    }
    if !store.settings.sound.plays(headless) {
        // Not `-no-audio`: that removes the sound card from Android, and the saved state would no longer fit.
        command.env("QEMU_AUDIO_DRV", "none");
    }
    let mut child = detach(&mut command).spawn().context("The engine could not start")?;
    let began = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("The engine stopped ({status}). {}", last_error(&fs::read_to_string(&log).unwrap_or_default()));
        }
        if let Ok(r) = find(store, name) {
            if copy.is_some() && device.dir.join("snapshots").join(begin).join("snapshot.pb").is_file() {
                wait_for_load(&log);
                if let Some(status) = child.try_wait()? {
                    bail!(
                        "The engine stopped ({status}). {}",
                        last_error(&fs::read_to_string(&log).unwrap_or_default())
                    );
                }
            }
            std::thread::spawn(move || child.wait());
            let _ = fs::remove_file(sleep_note(store, name));
            return Ok(r);
        }
        if GIVE_UP.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("The start of {name} was cancelled");
        }
        // The first start of a device writes its whole data image, which takes minutes on a slow drive.
        if began.elapsed() > Duration::from_secs(300) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("The engine did not answer within 5 minutes. Details: {}", log.display());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn wait_on<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(work)
}

pub fn set_layout(r: &Running, layout: usize) -> Result<()> {
    wait_on(async { Control::connect(r).await?.set_layout(layout).await })
}

/// Waits until Android can install apps.
pub fn wait_for_boot(r: &Running) -> Result<()> {
    wait_on(async {
        let mut control = Control::connect(r).await?;
        let began = Instant::now();
        while !control.booted().await? {
            if began.elapsed() > BOOT_LIMIT {
                bail!("{} runs, but Android has not booted within {} seconds", r.name, BOOT_LIMIT.as_secs());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    })?;
    wait_for_adb(r)
}

const BOOT_LIMIT: Duration = Duration::from_secs(240);

/// Stops a device and waits until the engine is gone, because it saves the state before that.
pub fn stop(r: &Running) -> Result<()> {
    let asked = wait_on(async { Control::connect(r).await?.shut_down().await });
    // The engine can break the connection before it answers, and stops all the same.
    if asked.is_err() && !stop_began(&Store::open()?.log_file(&r.name)) {
        return asked;
    }
    wait_for_end(r)
}

fn wait_for_end(r: &Running) -> Result<()> {
    let began = Instant::now();
    while r.alive() {
        if began.elapsed() > Duration::from_secs(90) {
            bail!("{} is still stopping", r.name);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

/// False on a server without a desktop.
pub fn has_screen() -> bool {
    !cfg!(target_os = "linux") || ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|v| std::env::var_os(v).is_some())
}

/// An error if the engine ended without being asked to, for example after a crash.
pub fn check_end(name: &str, log: &Path) -> Result<()> {
    if ended_in_order(&fs::read_to_string(log).unwrap_or_default()) {
        return Ok(());
    }
    bail!("{name} stopped unexpectedly. Start it again to continue. Details: {}", log.display())
}

/// Somebody asked the engine to stop, no matter who.
pub fn stop_began(log: &Path) -> bool {
    fs::read_to_string(log).is_ok_and(|l| l.contains("to shutdown gracefully"))
}

/// A stop writes the first line at its begin. Saving writes the second at its begin and the third at its end.
fn ended_in_order(log: &str) -> bool {
    log.contains("to shutdown gracefully") && (!log.contains("Saving with gfxstream") || save_time(log).is_some())
}

/// From the log of the last run.
pub fn last_save(log: &Path) -> Option<Duration> {
    save_time(&fs::read_to_string(log).ok()?)
}

fn save_time(log: &str) -> Option<Duration> {
    let (_, end) = log.rsplit_once("Saving snapshot 'default_boot' took ")?;
    end.split(' ').next()?.parse().ok().map(Duration::from_millis)
}

fn last_error(log: &str) -> String {
    if log.contains("requires hardware acceleration") {
        return if cfg!(windows) {
            "It needs hardware virtualisation. Turn it on in the BIOS, and turn on \"Windows Hypervisor Platform\" \
             under Windows features"
        } else {
            "It needs hardware virtualisation (KVM). Turn it on in the BIOS, and add your user to the group kvm"
        }
        .into();
    }
    let find = |word: &str| log.lines().rev().find(|l| l.contains(word)).map(str::trim);
    find("FATAL").or(find("ERROR")).or(log.lines().last()).unwrap_or("It gave no reason").into()
}

type Auth = Box<dyn FnMut(Request<()>) -> Result<Request<()>, Status> + Send + Sync>;

pub struct Control(EmulatorControllerClient<InterceptedService<Channel, Auth>>, Running);

impl Control {
    pub async fn connect(r: &Running) -> Result<Self> {
        let channel = Channel::from_shared(format!("http://127.0.0.1:{}", r.grpc_port))?
            .connect_timeout(Duration::from_secs(5))
            .connect()
            .await
            .context("The engine does not answer")?;
        let token: MetadataValue<_> = format!("Bearer {}", r.token).parse()?;
        let auth: Auth = Box::new(move |mut request| {
            request.metadata_mut().insert("authorization", token.clone());
            Ok(request)
        });
        Ok(Self(
            EmulatorControllerClient::with_interceptor(channel, auth).max_decoding_message_size(64 << 20),
            r.clone(),
        ))
    }

    pub async fn booted(&mut self) -> Result<bool> {
        Ok(self.0.get_status(()).await?.into_inner().booted)
    }

    async fn set_state(&mut self, state: RunState) -> Result<()> {
        self.0.set_vm_state(api::VmRunState { state: state as i32 }).await?;
        Ok(())
    }

    pub async fn paused(&mut self) -> Result<bool> {
        Ok(self.0.get_vm_state(()).await?.into_inner().state == RunState::Paused as i32)
    }

    /// True if the device was paused.
    async fn wake(&mut self) -> Result<bool> {
        let paused = self.paused().await?;
        if paused {
            self.set_state(RunState::Running).await?;
        }
        Ok(paused)
    }

    pub async fn screenshot(&mut self) -> Result<Vec<u8>> {
        let format = api::ImageFormat { format: api::image_format::ImgFormat::Png as i32, ..Default::default() };
        let image = self.0.get_screenshot(format).await?.into_inner().image;
        if image.is_empty() {
            bail!("The device has no picture yet. Try again in a moment");
        }
        Ok(image)
    }

    /// Frames as RGB bytes, at most `side` pixels in each direction. Sends one only when the screen changes.
    pub async fn screen(&mut self, side: u32) -> Result<tonic::Streaming<api::Image>> {
        let format = api::ImageFormat {
            format: api::image_format::ImgFormat::Rgb888 as i32,
            width: side,
            height: side,
            ..Default::default()
        };
        Ok(self.0.stream_screenshot(format).await?.into_inner())
    }

    /// `x` and `y` are device pixels of the unrotated screen.
    pub async fn touch(&mut self, x: i32, y: i32, down: bool) -> Result<()> {
        let touch = api::Touch { x, y, pressure: if down { 1024 } else { 0 }, ..Default::default() };
        self.0.send_touch(api::TouchEvent { touches: vec![touch], display: 0 }).await?;
        Ok(())
    }

    pub async fn swipe(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        const STEPS: i32 = 20;
        for i in 0..=STEPS {
            let at = |a: i32, b: i32| a + (b - a) * i / STEPS;
            self.touch(at(from.0, to.0), at(from.1, to.1), true).await?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        self.touch(to.0, to.1, false).await
    }

    /// A key by its web name, for example `GoHome`, `GoBack`, `AppSwitch`, `Power` or `Enter`.
    pub async fn key(&mut self, key: &str) -> Result<()> {
        let event =
            api::KeyboardEvent { key: key.into(), event_type: KeyEventType::Keypress as i32, ..Default::default() };
        self.0.send_key(event).await?;
        Ok(())
    }

    pub async fn text(&mut self, text: &str) -> Result<()> {
        self.0.send_key(api::KeyboardEvent { text: text.into(), ..Default::default() }).await?;
        Ok(())
    }

    /// Position in `LAYOUTS`.
    pub async fn layout(&mut self) -> Result<usize> {
        let mode = self.0.get_display_mode(()).await?.into_inner().value;
        let size = self.shell("wm size".into()).await.unwrap_or_default();
        let fits = |l: &Layout| l.mode == mode && l.area.is_none_or(|a| size.contains(a));
        // Desktop comes last and shares its mode with Tablet.
        LAYOUTS.iter().rposition(fits).context("The engine reports an unknown layout")
    }

    /// The engine changes only its side of the screen; Android has to change to the same size.
    pub async fn set_layout(&mut self, layout: usize) -> Result<()> {
        let l = LAYOUTS.get(layout).context("There is no such layout")?;
        self.0.set_display_mode(api::DisplayMode { value: l.mode }).await?;
        // 60.000004 is the rate Android lists for these modes; "0 false" keeps the change out of its settings.
        self.shell(format!(
            "cmd display set-user-preferred-display-mode {} {} 60.000004 0 false; wm size {}; wm density {}",
            l.width,
            l.height,
            l.area.unwrap_or("reset"),
            l.density
        ))
        .await?;
        Ok(())
    }

    async fn shell(&self, command: String) -> Result<String> {
        let running = self.1.clone();
        let out = tokio::task::spawn_blocking(move || adb(&running, &["shell", &command])).await??;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Turns the device; `quarter` counts quarter turns to the left.
    pub async fn rotate(&mut self, quarter: i32) -> Result<()> {
        self.pose([0.0, 0.0, [0.0, 90.0, 180.0, -90.0][quarter as usize % 4]]).await
    }

    /// Degrees around the three axes.
    pub async fn pose(&mut self, degrees: [f32; 3]) -> Result<()> {
        let value = api::PhysicalModelValue {
            target: api::physical_model_value::PhysicalType::Rotation as i32,
            value: Some(api::ParameterValue { data: degrees.to_vec() }),
            ..Default::default()
        };
        self.0.set_physical_model(value).await?;
        Ok(())
    }

    pub async fn copy(&mut self, text: String) -> Result<()> {
        self.0.set_clipboard(api::ClipData { text }).await?;
        Ok(())
    }

    pub async fn paste(&mut self) -> Result<String> {
        Ok(self.0.get_clipboard(()).await?.into_inner().text)
    }

    pub async fn shut_down(&mut self) -> Result<()> {
        let running = self.1.clone();
        if running.is_copy() {
            // Nothing of it is kept.
            self.wake().await?;
            return self.set_state(RunState::Shutdown).await;
        }
        // A failure must not keep the device on; the next start delivers the video.
        let _ = tokio::task::spawn_blocking(move || running.finish_recording()).await;
        // The engine always starts as a phone, so Android must not wake up in another layout, and it starts upright.
        let _ = self.set_layout(0).await;
        let _ = self.rotate(0).await;
        // Without a saved state the engine stops like a pulled plug, so Android writes its files first.
        let _ = self.shell("sync".into()).await;
        self.set_state(RunState::Shutdown).await
    }
}

const NO_ADB: &str = "adb was not found. Install Android platform-tools";

/// The adb of the user, or else the one that Forma downloaded.
pub fn find_adb(sdk: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let home = std::env::var_os("ANDROID_HOME").map(|h| PathBuf::from(h).join("platform-tools"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders = home.into_iter().chain(std::env::split_paths(&path)).chain([sdk.join("platform-tools")]);
    folders.map(|f| f.join(name)).find(|p| p.is_file())
}

/// adb for one device.
pub fn adb_command(r: &Running, args: &[&str]) -> Result<Command> {
    static ADB: OnceLock<PathBuf> = OnceLock::new();
    let exe = match ADB.get() {
        Some(exe) => exe,
        None => {
            let found = find_adb(&Store::open()?.sdk_dir()).context(NO_ADB)?;
            ADB.get_or_init(|| found)
        }
    };
    let mut command = Command::new(exe);
    command.args(["-s", &r.serial]).args(args).stdin(Stdio::null());
    quiet(&mut command);
    Ok(command)
}

/// Runs adb for one device and returns what it printed.
pub fn adb(r: &Running, args: &[&str]) -> Result<Vec<u8>> {
    let Output { status, stdout, stderr } = adb_command(r, args)?.output().context(NO_ADB)?;
    if !status.success() {
        let text = if stderr.is_empty() { &stdout } else { &stderr };
        bail!("{}", explain(String::from_utf8_lossy(text).trim(), &r.name));
    }
    Ok(stdout)
}

fn explain(error: &str, device: &str) -> String {
    // adb also says "not found" about files, so the whole form counts.
    if error.contains("device offline") || error.contains("device '") && error.contains("' not found") {
        return format!("{device} does not answer adb. Wait until Android has started and try again");
    }
    format!("adb: {error}")
}

pub fn install(r: &Running, apk: &Path) -> Result<()> {
    adb(r, &["install", "-r", &apk.to_string_lossy()]).map(drop)
}

/// Where files from this computer go on a device.
pub const INBOX: &str = "/sdcard/Download/";

/// Copies a file or a folder to the device.
pub fn push(r: &Running, file: &Path) -> Result<()> {
    adb(r, &["push", &file.to_string_lossy(), INBOX]).map(drop)
}

/// What is in a folder of the device. Folders end in a slash.
pub fn list_files(r: &Running, folder: &str) -> Result<Vec<String>> {
    // The shell of the device reads the name, so it is quoted.
    let out = adb(r, &["shell", &format!("ls -1Ap '{}'", folder.replace('\'', r"'\''"))])?;
    Ok(String::from_utf8_lossy(&out).lines().map(|l| l.trim_end_matches('\r').to_string()).collect())
}

/// A port that leads from this computer to the device, or back.
#[derive(Clone, Debug, PartialEq)]
pub struct Port {
    pub back: bool,
    pub computer: u16,
    pub device: u16,
}

impl Port {
    fn way(&self) -> &'static str {
        if self.back { "reverse" } else { "forward" }
    }

    /// The side that listens comes first.
    fn ends(&self) -> [String; 2] {
        let (from, to) = if self.back { (self.device, self.computer) } else { (self.computer, self.device) };
        [from, to].map(|p| format!("tcp:{p}"))
    }

    pub fn open(&self, r: &Running) -> Result<()> {
        let [from, to] = self.ends();
        // Never take a port away from another device.
        adb(r, &[self.way(), "--no-rebind", &from, &to]).map(drop)
    }

    pub fn close(&self, r: &Running) -> Result<()> {
        adb(r, &[self.way(), "--remove", &self.ends()[0]]).map(drop)
    }

    pub fn all(r: &Running) -> Result<Vec<Self>> {
        let mut ports = Vec::new();
        for back in [false, true] {
            let way = if back { "reverse" } else { "forward" };
            let list = adb(r, &[way, "--list"])?;
            ports.extend(String::from_utf8_lossy(&list).lines().filter_map(|l| Self::read(l, back, &r.serial)));
        }
        Ok(ports)
    }

    /// Reads a line like `emulator-5554 tcp:8080 tcp:80`. adb lists the forwards of all devices.
    fn read(line: &str, back: bool, serial: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        if words.next()? != serial && !back {
            return None;
        }
        let mut port = || words.next()?.strip_prefix("tcp:")?.parse().ok();
        let (from, to) = (port()?, port()?);
        Some(if back { Self { back, computer: to, device: from } } else { Self { back, computer: from, device: to } })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_own_port_needs_a_control_port() {
        let port = |line: &str| own_port(&line.split(' ').map(String::from).collect::<Vec<_>>());
        assert_eq!((port("-port 5570"), port("-verbose -ports 5580,5581")), (Some(5570), Some(5580)));
        assert_eq!((port("-port 5570 -grpc 9000"), port("-verbose"), port("-port")), (None, None, None));
    }

    #[test]
    fn only_a_quiet_android_is_idle() {
        let long_ago = Instant::now().checked_sub(Duration::from_secs(600)).unwrap();
        let after = |last, now| {
            let mut idle = Idle { used: long_ago, last };
            idle.quiet(now);
            idle.used == long_ago
        };
        assert!(after(Some((100.0, 1000.0)), Some((1100.0, 7000.0))));
        assert!(!after(Some((100.0, 1000.0)), Some((6100.0, 7000.0))), "a test runs");
        assert!(!after(None, Some((0.0, 1.0))) && !after(Some((0.0, 1.0)), None), "nothing is known");
        assert!(!after(Some((100.0, 1000.0)), Some((10.0, 90.0))), "Android started again");
    }

    #[test]
    fn reads_the_processor_use() {
        let stat =
            "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 50 0 25 400 25 0 0 0 0 0\ncpu1 50 0 25 400 25 0 0 0 0 0\nintr 1";
        assert_eq!(read_processor(stat).unwrap(), (150.0, 500.0));
        assert!(read_processor("").is_err() && read_processor("cpu  1 2").is_err());
    }

    #[test]
    fn copies_need_enough_memory() {
        assert!(memory_fits(Some(5296), 4096, 1).is_ok() && memory_fits(Some(5295), 4096, 1).is_err());
        assert!(memory_fits(Some(10000), 4096, 2).is_err() && memory_fits(None, 4096, 9).is_ok());
        assert!(!cfg!(any(windows, target_os = "linux")) || free_memory().is_some_and(|m| m > 0));
    }

    #[test]
    fn an_agent_gets_the_device_that_runs() {
        let device = |name: &str, port: u16| Running {
            name: name.into(),
            serial: format!("emulator-{port}"),
            pid: 1,
            grpc_port: 1,
            token: String::new(),
            dir: PathBuf::new(),
            begin: String::new(),
            saves: true,
        };
        let both = || vec![device("two", 5556), device("one", 5554)];
        assert_eq!(instead(both(), "three").unwrap().name, "one");
        assert_eq!(instead(both(), "two"), None, "it runs itself");
        assert_eq!(instead(vec![], "one"), None);
    }

    #[test]
    fn agents_start_one_device_after_the_other() {
        let (mut store, root) = crate::store::tests::store("claim");
        fs::create_dir_all(store.avd_home()).unwrap();
        fs::write(store.avd_home().join("two.ini"), "path=/x\nforma.image=a").unwrap();
        let first = claim(&store, "one").unwrap();
        let (done, answer) = std::sync::mpsc::channel();
        let second = store.clone();
        std::thread::spawn(move || done.send(claim(&second, "two").is_ok()));
        assert!(answer.recv_timeout(Duration::from_millis(600)).is_err(), "the second agent waits");
        drop(first);
        assert!(answer.recv_timeout(Duration::from_secs(5)).unwrap());
        let start = File::create(start_lock(&store, "two")).unwrap();
        start.lock().unwrap();
        assert!(is_starting(&store, "two") && !is_starting(&store, "one"));
        drop(start);
        store.settings.copies = true;
        let _both = (claim(&store, "one").unwrap(), claim(&store, "two").unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copies_need_the_permission_of_the_user() {
        assert!(!crate::store::Settings::default().copies);
        assert!(copies_fit(false, 9, 0, 1).is_err());
        assert!(copies_fit(true, 2, 1, 1).is_ok() && copies_fit(true, 2, 2, 1).is_err());
        assert!(copies_fit(true, 2, 0, 3).is_err());
    }

    #[test]
    fn knows_where_a_start_begins() {
        let of = |line: &str| begin(&line.split(' ').map(String::from).collect::<Vec<_>>()).to_string();
        assert_eq!([of("-gpu host"), of("-snapshot clean"), of("-snapshot a -no-snapshot-load")], [QUICK, "clean", ""]);
    }

    #[test]
    fn a_name_tells_a_copy_from_its_device() {
        assert_eq!((split_copy("one"), split_copy("one~5556")), (("one", None), ("one", Some(5556))));
        assert!(!valid_name("one~5556"), "no device can have the name of a copy");
        let (store, root) = crate::store::tests::store("copies");
        fs::create_dir_all(store.avd_home()).unwrap();
        fs::write(store.avd_home().join("one.ini"), "path=/x\nforma.image=a").unwrap();
        let (first, _kept) = new_copy(&store, "one").unwrap();
        let (second, _) = new_copy(&store, "one").unwrap();
        assert!(first != second && split_copy(&first).0 == "one", "a reserved port is not given twice");
        assert!(new_copy(&store, "two").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reads_the_ports_of_one_device() {
        let read = |line: &str, back| Port::read(line, back, "emulator-5554");
        let port = Port { back: false, computer: 8080, device: 80 };
        assert_eq!(read("emulator-5554 tcp:8080 tcp:80", false), Some(port.clone()));
        assert_eq!(port.ends(), ["tcp:8080", "tcp:80"]);
        assert_eq!(read("emulator-5556 tcp:8080 tcp:80", false), None, "another device");
        assert_eq!(read("host-13 tcp:80 tcp:8080", true), Some(Port { back: true, ..port }));
        assert_eq!(read("emulator-5554 tcp:9 localabstract:x", false), None);
    }

    #[test]
    fn explains_an_unreachable_device() {
        assert!(explain("adb: device 'emulator-5554' not found", "one").starts_with("one does not answer"));
        assert_eq!(explain("remote object '/x' not found", "one"), "adb: remote object '/x' not found");
    }

    #[test]
    fn tells_a_stop_from_a_crash() {
        let stop = "INFO | Wait for emulator (pid 1) 20 seconds to shutdown gracefully before kill\n";
        let half = format!("{stop}INFO | Saving with gfxstream=1\n");
        let full = format!("{half}INFO | Saving snapshot 'default_boot' took 9197 ms\n");
        assert!(ended_in_order(stop) && ended_in_order(&full));
        assert!(!ended_in_order("INFO | Successfully loaded snapshot") && !ended_in_order(&half));
        assert_eq!(save_time(&full), Some(Duration::from_millis(9197)));
    }

    #[test]
    fn a_recording_moves_to_its_place_once() {
        let dir = std::env::temp_dir().join(format!("forma-video-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(deliver(&dir).unwrap(), None);
        let to = dir.join("my video.webm");
        fs::write(dir.join(VIDEO), "video").unwrap();
        fs::write(dir.join(NOTE), to.to_str().unwrap()).unwrap();
        assert_eq!(deliver(&dir).unwrap(), Some(to.clone()));
        assert_eq!(fs::read_to_string(&to).unwrap(), "video");
        assert_eq!(deliver(&dir).unwrap(), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reports_the_line_that_explains_the_failure() {
        let log = "INFO | start\nFATAL | Broken AVD system path\nINFO | bye";
        assert_eq!(last_error(log), "FATAL | Broken AVD system path");
        assert_eq!(last_error(""), "It gave no reason");
    }
}

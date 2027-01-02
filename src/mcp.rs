//! MCP server over stdin and stdout. It opens no network port, so only the program that started it can use it.

use crate::catalog::{Catalog, dotted};
use crate::download::{Jobs, Phase, human};
use crate::engine::{self, Control, Idle, LAYOUTS, Running};
use crate::spec::{self, Spec};
use crate::store::{Store, valid_name};
use crate::ui::{self, Wanted};
use crate::window;
use anyhow::{Context, Result, bail};
use base64::Engine;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

const INSTRUCTIONS: &str = "\
Forma downloads Android system images and runs them as devices on this computer.

Steps: list_devices first. If a device runs, the user or another agent opened it: work on that one, whatever its \
name. If none runs, call start_device with a device of the list. Only if the list is empty: list_images, \
download_image, create_device. At the end call stop_device, but only for a device that you started.

One device at a time: while throwaway copies are off in the settings of the user, start_device gives you the device \
that already runs, even if you ask for another one. The answer then says already_ran; use the name and the adb_serial \
in it. Other projects may use the same device, so remove only your own apps and do not stop, reset or wipe it. Do not \
start a second emulator in another way, such as the shell, adb or Android Studio.

Ways to start a device (start_device):
- mode left out, the normal case: a window, so the user sees the device and can use it at the same time. Without a \
desktop session it runs headless. A device that already runs stays as it is.
- mode window: also opens a window for a device that runs headless.
- mode headless: no window. Only if the user asked for it. All tools and adb work.
- fresh_boot true: Android boots from the beginning. Otherwise it continues from the saved state within seconds.
- save_state false: nothing is saved at the stop, so the next start boots from the beginning. Apps and files stay.
- copy true: a throwaway copy, for tests that must start clean or run side by side. Its name, like phone~5556, is \
in the answer. Nothing it does reaches the device. Only if the user turned copies on.
- layout phone, foldable, tablet or desktop: the screen size and density. set_layout changes it while the device runs, \
so one device tests all of them.
- wait_for_boot true: returns when Android is ready for apps.

Device as code: a file forma.toml declares a device with its apps, permissions, files and settings, like Bicep or \
Terraform for a server. If the project of the user has one, use it instead of create_device: plan_environment shows \
what would change, apply_environment makes it so, and a second call changes nothing. environment_format explains the \
file; write one when a test needs apps or settings. The strongest use is apply_environment with copies: the device is \
prepared once, and each copy then starts within seconds with everything installed. Give every test or agent its own \
copy and work on it with tap_element and the other tools. Between two tests call reset_copy: the \
name stays the same and it needs no more memory. Call pause_copy when a copy has to wait. Stop your copies at the end.

Copies are off until the user turns them on in Forma under Settings, and the user sets how many may run at once. If \
a tool says so, ask the user; do not work around it. Without copies use the device itself, with snapshot save and load \
for a clean start.

If the user turned sleep on in Settings, a device that nobody uses for some minutes saves its state and stops, and a \
copy pauses. list_devices shows it as asleep or paused. Every tool wakes it by itself and it continues where it was; \
adb on your own does not, so call wait_for_element or read_screen first.

Each device uses about 5 GB of memory. Several can run at once only if the user turned copies on or started them. \
After the start use adb with the returned adb_serial, or the tools here.

Work with an app: read_screen lists the elements with their text, id and state, without a picture. tap_element and \
wait_for_element find one by text, id or description and wait for it, so no pause and no guessed coordinates are \
needed. Use screenshot only to judge how something looks. After a failure read_crashes gives the stack trace.

Repeat a test from the same point: snapshot with action save, and later action load. set_network and set_location \
change what the app meets.

android_cli runs Google's own Android CLI, if the user installed it: official docs, Compose previews, profiler, APK \
analysis, Crashlytics, building a project. Use the tools of Forma for devices, screens and input.

Deleting a device always needs a click by the user in Forma. Stop only the devices that you started.";

/// Also returns whether the device ran before.
fn start(p: &StartDevice) -> Result<(Running, bool)> {
    let mut store = Store::open()?;
    if p.copy {
        return Ok((start_copy(&store, p)?, false));
    }
    if p.snapshot.is_some() {
        bail!("snapshot is for copy. On a running device use the tool snapshot with action load");
    }
    let (_turn, other) = engine::claim(&store, &p.device)?;
    let runs = other.or_else(|| engine::find(&store, &p.device).ok());
    if let Some(r) = runs.as_ref().filter(|_| p.fresh_boot || p.save_state.is_some()) {
        bail!(
            "{} already runs. fresh_boot and save_state count only at the start, so leave them out to use it",
            r.name
        );
    }
    let name = runs.as_ref().map_or(&p.device, |r| &r.name);
    let mut options: Vec<String> = Vec::new();
    if p.fresh_boot {
        options.push("-no-snapshot-load".into());
    }
    store.settings.save_state = p.save_state.unwrap_or(store.settings.save_state);
    if !wants_window(p.mode, runs.is_some(), engine::has_screen())? || window::is_open(&store, name) {
        return Ok((engine::start(&store, name, true, &options)?, runs.is_some()));
    }
    // The device starts here, with its options, and the window then connects to it.
    let running = engine::start(&store, name, false, &options)?;
    window::show(&running)?;
    Ok((running, runs.is_some()))
}

fn start_copy(store: &Store, p: &StartDevice) -> Result<Running> {
    if p.save_state == Some(true) {
        bail!("A copy never saves its state");
    }
    if !store.settings.copies {
        bail!(
            "Throwaway copies are turned off. Only the user can turn them on, in Forma under Settings. Call \
             start_device without copy: it gives you the device that already runs, or starts this one"
        );
    }
    let window = wants_window(p.mode, false, engine::has_screen())?;
    let mut options: Vec<String> = p.fresh_boot.then(|| "-no-snapshot-load".into()).into_iter().collect();
    options.extend(p.snapshot.iter().flat_map(|name| ["-snapshot".into(), name.clone()]));
    engine::check_snapshot(store, &p.device, &options)?;
    let (name, _port) = engine::new_copy(store, &p.device)?;
    let running = engine::start(store, &name, !window, &options)?;
    if window {
        window::show(&running)?;
    }
    Ok(running)
}

#[derive(Default)]
struct Server {
    catalog: OnceCell<Catalog>,
    jobs: Jobs,
    /// The devices that this server started, and when a tool last used each.
    used: Used,
}

/// How long list_devices waits for one device.
const ANSWER: Duration = Duration::from_secs(3);

/// Longest answer of the Android CLI. The end counts, because errors of a build are there.
const MOST_TEXT: usize = 40_000;

type Used = Arc<Mutex<HashMap<String, Instant>>>;

/// Puts the devices of this server to sleep when nobody uses them. A device window looks after its own device.
fn watch(used: &Used) {
    let mut idle: HashMap<String, Idle> = HashMap::new();
    loop {
        std::thread::sleep(Idle::EVERY);
        let Ok(store) = Store::open() else { continue };
        let limit = Duration::from_secs(60 * u64::from(store.settings.sleep_after));
        let names: Vec<String> = used.lock().unwrap().keys().cloned().collect();
        idle.retain(|name, _| names.contains(name));
        for name in names {
            let Some(r) = engine::find(&store, &name).ok().filter(|_| !limit.is_zero()) else {
                idle.remove(&name);
                continue;
            };
            let Some(touched) = used.lock().unwrap().get(&name).copied() else { continue };
            let state = idle.entry(name.clone()).or_insert_with(Idle::new);
            if !window::is_open(&store, &name) && state.over(&r, touched, limit) {
                idle.remove(&name);
                if let Err(e) = engine::sleep(&store, &r) {
                    eprintln!("{name} stays awake: {e:#}");
                }
            }
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ListImages {
    /// Also list beta, canary, extension and 16 KB page size builds.
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ImageId {
    /// Image id from list_images.
    image: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Name {
    /// Device name from list_devices.
    device: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct AndroidCli {
    /// The command and its arguments, one entry each, like ["docs", "search", "app widgets"]. ["--help"] lists the
    /// commands, and [COMMAND, "--help"] explains one.
    args: Vec<String>,
    /// Full path of the folder to run in, for example the Android project. Needed for describe, build, run, preview.
    folder: Option<String>,
    /// A device that the command uses. Forma wakes it first. Also pass its adb_serial in args, as --device=SERIAL.
    device: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Pause {
    /// Name of the copy, like phone~5556.
    device: String,
    /// false continues it.
    #[serde(default = "yes")]
    paused: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, schemars::JsonSchema)]
struct CreateDevice {
    /// New name: letters, digits, dots, dashes and underscores.
    name: String,
    /// Installed image id from list_images.
    image: String,
}

#[derive(Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Mode {
    /// A window on the desktop, so the user can watch and touch the device too.
    Window,
    /// No window. Only if the user asked for it. The device works the same for every tool here and for adb.
    Headless,
}

/// Whether to open a window. Without a mode a device that runs stays as the user has it.
fn wants_window(mode: Option<Mode>, runs: bool, screen: bool) -> Result<bool> {
    match mode {
        Some(Mode::Window) if !screen => bail!("There is no desktop session for a window. Use mode headless"),
        Some(Mode::Window) => Ok(true),
        Some(Mode::Headless) => Ok(false),
        None => Ok(screen && !runs),
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
struct StartDevice {
    device: String,
    /// window or headless. Leave it out: a device then starts with a window if there is a desktop, and one that runs
    /// stays as it is.
    mode: Option<Mode>,
    /// Boot Android from the beginning instead of continuing from the saved state. Apps and files stay.
    #[serde(default)]
    fresh_boot: bool,
    /// Whether stopping saves the state, so that the next start is fast. The user's setting when left out.
    save_state: Option<bool>,
    /// Start a throwaway copy instead. It begins at the saved state of the device within seconds, changes nothing on
    /// it and is gone at the stop. The answer has the name of the copy; use that name in all other tools. Several
    /// copies can run at once, but not while the device itself runs.
    #[serde(default)]
    copy: bool,
    /// With copy: begin at this snapshot instead of the last saved state. Copies that run together need the
    /// same one.
    snapshot: Option<String>,
    /// phone, foldable, tablet or desktop. A device starts as phone. Implies wait_for_boot.
    layout: Option<String>,
    /// Return only when Android has booted and apps can be installed. A first boot takes a minute or more.
    #[serde(default)]
    wait_for_boot: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SetLayout {
    device: String,
    /// phone, foldable, tablet or desktop.
    layout: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct InstallApk {
    device: String,
    /// Full path of the APK file on this computer.
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Input {
    device: String,
    /// Tap at [x, y] in pixels of the upright screen. With swipe_to this is where the swipe starts.
    tap: Option<[i32; 2]>,
    /// End the touch at [x, y] instead.
    swipe_to: Option<[i32; 2]>,
    /// Text to type into the focused field.
    text: Option<String>,
    /// Key to press: GoHome, GoBack, AppSwitch, Power, AudioVolumeUp, AudioVolumeDown, Enter or Backspace.
    key: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ReadLogs {
    device: String,
    /// Logcat filter, for example "ActivityManager:I *:S". Everything when left out.
    filter: Option<String>,
    /// Newest lines to return, 200 when left out.
    lines: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Find {
    device: String,
    /// Text on the element. An exact match wins, otherwise a part of the text in any case fits.
    text: Option<String>,
    /// Resource id, for example "com.example:id/send" or only "send".
    id: Option<String>,
    /// Description for screen readers, for icons without text.
    description: Option<String>,
    /// Seconds to wait for it, 10 when left out and at most 120.
    timeout: Option<u64>,
}

impl Find {
    fn split(self) -> (String, Wanted, Duration) {
        let limit = Duration::from_secs(self.timeout.unwrap_or(10).min(120));
        (self.device, Wanted { text: self.text, id: self.id, description: self.description }, limit)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
struct TapElement {
    #[serde(flatten)]
    find: Find,
    /// Which one if several fit, counted from 0.
    number: Option<usize>,
    /// Touch it for almost a second.
    #[serde(default)]
    long: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct WaitElement {
    #[serde(flatten)]
    find: Find,
    /// Wait until it is no longer there, for example a progress bar.
    #[serde(default)]
    gone: bool,
}

#[derive(Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum SnapshotAction {
    /// Names of the snapshots.
    List,
    /// Keep everything on the device as it is now. An existing snapshot with this name is replaced.
    Save,
    /// Go back to a snapshot. Everything that changed on the device since then is lost.
    Load,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Snapshot {
    device: String,
    action: SnapshotAction,
    /// Letters, digits, dots, dashes and underscores. Needed for save and load.
    name: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ReadCrashes {
    device: String,
    /// Only this app, for example "com.example.app".
    package: Option<String>,
    /// Newest reports to return, 5 when left out.
    most: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SetNetwork {
    device: String,
    /// false turns on flight mode: no mobile data and no Wi-Fi.
    online: Option<bool>,
    /// Speed of mobile data: full, lte, hsdpa, umts, edge or gsm.
    speed: Option<String>,
    /// Strength of the mobile signal, 0 to 4.
    signal: Option<u8>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SetLocation {
    device: String,
    latitude: f64,
    longitude: f64,
    /// Metres, 0 when left out.
    #[serde(default)]
    altitude: f64,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Environment {
    /// Full path of forma.toml or of its folder.
    path: Option<String>,
    /// The text of such a file, instead of path.
    toml: Option<String>,
    /// With toml: full path of the folder where its relative paths start.
    folder: Option<String>,
}

impl Environment {
    fn open(&self) -> Result<Spec> {
        match (&self.path, &self.toml) {
            (Some(path), None) if Path::new(path).is_absolute() => Spec::open(Path::new(path)),
            (None, Some(toml)) => {
                let folder = self.folder.as_deref().map(Path::new);
                if folder.is_some_and(|f| !f.is_absolute()) {
                    bail!("folder needs a full path");
                }
                // Without a folder only full paths work, because the folder of this server means nothing to the user.
                Spec::read(toml, folder.unwrap_or(Path::new("/")))
            }
            _ => bail!("Give either path, as a full path, or toml"),
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Apply {
    #[serde(flatten)]
    environment: Environment,
    /// Start this many throwaway copies of the finished device, instead of the device itself. Each needs
    /// about 5 GB of memory.
    copies: Option<usize>,
    /// window or headless. Leave it out: a device then starts with a window if there is a desktop, and one that runs
    /// stays as it is.
    mode: Option<Mode>,
}

fn apply(p: &Apply) -> Result<serde_json::Value> {
    if p.copies == Some(0) {
        bail!("copies starts at 1. Leave it out for the device itself");
    }
    let (spec, store) = (p.environment.open()?, Store::open()?);
    let runs = p.copies.is_none() && engine::find(&store, &spec.name).is_ok();
    let headless = !wants_window(p.mode, runs, engine::has_screen())?;
    if store.installed_revision(&spec.image).is_none() {
        // A download takes longer than most clients wait.
        bail!(
            "The image is not installed. Call download_image with {}, wait until it is installed, try again",
            spec.image
        );
    }
    // A file declares its own device, so another one cannot take its place.
    let _turn = match p.copies {
        None => match engine::claim(&store, &spec.name)? {
            (_, Some(other)) => bail!(
                "{0} already runs, and while throwaway copies are turned off AI agents use only one device at a time. \
                 Use {0}, or ask the user to stop it or to turn copies on, in Forma under Settings",
                other.name
            ),
            (turn, None) => Some(turn),
        },
        Some(_) => None,
    };
    let done = Mutex::new(Vec::new());
    let started = spec.run(&store, p.copies, headless, &|line| done.lock().unwrap().push(line.to_string()));
    let done = done.into_inner()?;
    // What was applied before a failure stays, so the agent must know it.
    let started = started.with_context(|| format!("Done before the error: {done:?}"))?;
    let devices: Vec<_> = started.iter().map(|r| json!({"device": r.name, "adb_serial": r.serial})).collect();
    Ok(json!({"changes": done, "devices": devices}))
}

fn text(result: Result<serde_json::Value>) -> Result<String, String> {
    result.map(|v| v.to_string()).map_err(|e| format!("{e:#}"))
}

impl Server {
    async fn catalog(&self) -> Result<&Catalog> {
        self.catalog.get_or_try_init(|| async { tokio::task::spawn_blocking(Catalog::fetch).await? }).await
    }

    fn touch(&self, device: &str) {
        if let Some(used) = self.used.lock().unwrap().get_mut(device) {
            *used = Instant::now();
        }
    }

    async fn control(&self, device: &str) -> Result<Control> {
        // Any tool continues a paused copy and a device that sleeps.
        let running = self.with(device, |r| Ok(r.clone())).await?;
        Control::connect(&running).await
    }

    /// Does slow work with a running device beside the server.
    async fn with<T: Send + 'static>(
        &self,
        device: &str,
        work: impl FnOnce(&Running) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.touch(device);
        let name = device.to_string();
        let result = tokio::task::spawn_blocking(move || {
            let store = Store::open()?;
            // To wake a device is to start it.
            let _turn = match engine::asleep(&store, &name).then(|| engine::claim(&store, &name)).transpose()? {
                Some((_, Some(other))) => {
                    bail!("{name} sleeps, and {0} runs now. Use {0} instead", other.name)
                }
                turn => turn,
            };
            work(&engine::awake(&store, &name, true)?)
        })
        .await?;
        self.touch(device);
        result
    }

    async fn adb(&self, device: &str, args: Vec<String>) -> Result<String> {
        let args = move |r: &Running| engine::adb(r, &args.iter().map(String::as_str).collect::<Vec<_>>());
        Ok(String::from_utf8_lossy(&self.with(device, args).await?).into_owned())
    }
}

#[tool_router]
impl Server {
    /// List the Android system images Google offers, with size, whether each is installed, and the recommended one.
    #[tool(annotations(read_only_hint = true))]
    async fn list_images(&self, Parameters(p): Parameters<ListImages>) -> Result<String, String> {
        text(
            async {
                let (store, catalog) = (Store::open()?, self.catalog().await?);
                let best = catalog.recommended().map(|b| b.id.clone());
                let images: Vec<_> = catalog
                    .images
                    .iter()
                    .filter(|i| p.all || !i.special)
                    .map(|i| {
                        json!({"image": i.id, "name": i.title(), "detail": i.detail(), "revision": dotted(&i.revision),
                        "size": human(i.size), "installed": store.installed_revision(&i.id).is_some(),
                        "recommended": Some(&i.id) == best.as_ref()})
                    })
                    .collect();
                Ok(json!({"engine_installed": store.installed_revision("emulator"), "images": images}))
            }
            .await,
        )
    }

    /// Download an image in the background, with the emulator engine if it is missing. Ask download_status for the
    /// progress. Calling it again resumes a stopped download. The user must have accepted Google's licence in Forma.
    #[tool]
    async fn download_image(&self, Parameters(p): Parameters<ImageId>) -> Result<String, String> {
        text(
            async {
                self.jobs.start(&Store::open()?, self.catalog().await?, &p.image)?;
                Ok(json!({"started": p.image}))
            }
            .await,
        )
    }

    /// Progress of the downloads that this server started.
    #[tool(annotations(read_only_hint = true))]
    async fn download_status(&self) -> Result<String, String> {
        let list: Vec<_> = self
            .jobs
            .all()
            .into_iter()
            .map(|(id, job)| {
                let p = job.control.snapshot();
                let state = match &*job.result.lock().unwrap() {
                    Some(Ok(())) => "installed".to_string(),
                    Some(Err(e)) => format!("stopped: {e}"),
                    None => match p.phase {
                        Phase::Downloading => "downloading",
                        Phase::Checking => "checking the checksum",
                        Phase::Unpacking => "unpacking",
                        Phase::Finishing => "setting up",
                    }
                    .into(),
                };
                json!({"image": id, "part": *job.current.lock().unwrap(), "state": state, "done": human(p.done),
                    "total": human(p.total), "percent": p.done * 100 / p.total.max(1),
                    "speed": format!("{}/s", human(p.bytes_per_second as u64))})
            })
            .collect();
        text(Ok(json!(list)))
    }

    /// List the devices of Forma and which of them run, with the adb serial, the layout and whether Android has booted.
    #[tool(annotations(read_only_hint = true))]
    async fn list_devices(&self) -> Result<String, String> {
        text(
            async {
                let store = Store::open()?;
                let devices = store.devices();
                let running = engine::running(&devices);
                let mut list = Vec::new();
                for d in devices {
                    let mut entry = json!({"device": d.name, "image": d.image, "running": false});
                    if engine::asleep(&store, &d.name) {
                        entry["asleep"] = json!(true);
                    }
                    if let Some(r) = running.iter().find(|r| r.name == d.name) {
                        entry["running"] = json!(true);
                        entry["adb_serial"] = json!(r.serial);
                        let open = window::is_open(&store, &d.name);
                        entry["mode"] = json!(if open { "window" } else { "headless" });
                        // An engine that is stopping may never answer.
                        let state = async {
                            let mut c = Control::connect(r).await?;
                            Ok::<_, anyhow::Error>((c.booted().await?, c.layout().await?))
                        };
                        if let Ok(Ok((booted, layout))) = tokio::time::timeout(ANSWER, state).await {
                            entry["booted"] = json!(booted);
                            entry["layout"] = json!(LAYOUTS.get(layout).map(|l| l.name));
                        }
                    }
                    list.push(entry);
                }
                for r in running.iter().filter(|r| r.is_copy()) {
                    let device = engine::split_copy(&r.name).0;
                    let paused = async { Control::connect(r).await?.paused().await };
                    let paused = matches!(tokio::time::timeout(ANSWER, paused).await, Ok(Ok(true)));
                    list.push(json!({"device": r.name, "copy_of": device, "running": true, "paused": paused,
                        "adb_serial": r.serial}));
                }
                Ok(json!(list))
            }
            .await,
        )
    }

    /// The format of forma.toml, as an example with every field explained. It declares a device with its Android
    /// version, apps, permissions, files and settings.
    #[tool(annotations(read_only_hint = true))]
    async fn environment_format(&self) -> String {
        spec::TEMPLATE.into()
    }

    /// Show what apply_environment would change: + adds, ~ changes, - removes. Changes nothing. An empty list means
    /// that the device matches the file.
    #[tool(annotations(read_only_hint = true))]
    async fn plan_environment(&self, Parameters(p): Parameters<Environment>) -> Result<String, String> {
        let plan = tokio::task::spawn_blocking(move || {
            let spec = p.open()?;
            let changes: Vec<_> = spec.plan(&Store::open()?)?.iter().map(ToString::to_string).collect();
            Ok(json!({"device": spec.name, "changes": changes}))
        });
        text(plan.await.map_err(Into::into).flatten())
    }

    /// Make a device match a forma.toml: create it if needed, start it, install the apps, grant permissions, copy
    /// files and change settings. Only what changed is applied. Returns when Android and all apps are ready, a first
    /// time after some minutes. With copies it returns that many throwaway copies, each with everything
    /// installed; use their names in the other tools. Removes apps, files and settings that it added earlier and
    /// that are no longer in the file.
    #[tool]
    async fn apply_environment(&self, Parameters(p): Parameters<Apply>) -> Result<String, String> {
        let result = tokio::task::spawn_blocking(move || apply(&p)).await.map_err(Into::into).flatten();
        for device in result.iter().flat_map(|v| v["devices"].as_array()).flatten() {
            let name = device["device"].as_str().unwrap_or_default().to_string();
            self.used.lock().unwrap().insert(name, Instant::now());
        }
        text(result)
    }

    /// Create a device from an installed image. Only if list_devices shows none, or if the user asks for a new one: a
    /// project does not need its own device. It can switch between phone, foldable, tablet and desktop.
    #[tool]
    async fn create_device(&self, Parameters(p): Parameters<CreateDevice>) -> Result<String, String> {
        text((|| Ok(json!({"created": Store::open()?.create_device(&p.name, &p.image)?.name})))())
    }

    /// Get a device to work on. If one runs already and the user has not turned throwaway copies on, this returns that one
    /// with already_ran, even if you ask for another; use the name in the answer. Otherwise it starts the device, with a
    /// window unless you ask for headless. Without wait_for_boot it returns when the engine answers; ask
    /// list_devices until booted is true. On a device that already runs, mode window opens its window; the boot
    /// options need a stopped device.
    #[tool]
    async fn start_device(&self, Parameters(p): Parameters<StartDevice>) -> Result<String, String> {
        text(
            async {
                let layout = p.layout.as_deref().map(engine::layout_number).transpose()?;
                let wait = p.wait_for_boot || layout.is_some();
                let asked = p.device.clone();
                let (r, ran) = tokio::task::spawn_blocking(move || start(&p)).await??;
                let ours = self.used.lock().unwrap().contains_key(&r.name);
                if !ran {
                    self.used.lock().unwrap().insert(r.name.clone(), Instant::now());
                }
                let open = window::is_open(&Store::open()?, &r.name);
                let mut answer = json!({"started": r.name, "adb_serial": r.serial, "booted": false,
                    "mode": if open { "window" } else { "headless" }});
                if ran && !ours {
                    answer["already_ran"] = json!(true);
                    let instead =
                        if r.name == asked { String::new() } else { format!(", so use it instead of {asked}") };
                    answer["note"] = json!(format!(
                        "{} already ran{instead}. The user or another agent may need it: do not stop it",
                        r.name
                    ));
                }
                if wait {
                    let device = r.clone();
                    tokio::task::spawn_blocking(move || engine::wait_for_boot(&device)).await??;
                    answer["booted"] = json!(true);
                    if let Some(l) = layout {
                        Control::connect(&r).await?.set_layout(l).await?;
                        answer["layout"] = json!(LAYOUTS[l].name);
                    }
                }
                Ok(answer)
            }
            .await,
        )
    }

    /// Stop a running device. Only one that you started, unless the user asks for it. Its state is saved, unless the user turned that off in Forma.
    #[tool]
    async fn stop_device(&self, Parameters(p): Parameters<Name>) -> Result<String, String> {
        text(
            async {
                let store = Store::open()?;
                if engine::asleep(&store, &p.device) && engine::find(&store, &p.device).is_err() {
                    bail!("{} sleeps, so it is stopped and saved already", p.device);
                }
                self.control(&p.device).await?.shut_down().await?;
                self.used.lock().unwrap().remove(&p.device);
                Ok(json!({"stopping": p.device}))
            }
            .await,
        )
    }

    /// Take a throwaway copy back to the moment where it began, with its layout and ports. Use it between two tests
    /// instead of a second copy: it needs no more memory and the name stays the same. A window of the copy closes.
    #[tool(annotations(destructive_hint = true))]
    async fn reset_copy(&self, Parameters(p): Parameters<Name>) -> Result<String, String> {
        text(self.with(&p.device, engine::reset).await.map(|()| json!({"reset": p.device})))
    }

    /// Pause a throwaway copy while you do something else for a while: it then uses almost no processor time. Every
    /// other tool continues it by itself. Before you use adb on your own call this with paused false.
    #[tool]
    async fn pause_copy(&self, Parameters(p): Parameters<Pause>) -> Result<String, String> {
        let work = move |r: &Running| if p.paused { engine::pause(r) } else { Ok(()) };
        text(self.with(&p.device, work).await.map(|()| json!({"device": p.device, "paused": p.paused})))
    }

    /// Run Google's Android CLI: search the official Android docs (docs), render Compose previews without a device
    /// (preview), record traces and heap dumps (profiler), look into an APK (analyze), read crashes from Crashlytics
    /// (signals), create, describe, build and run a project, and list Google's skills (skills). If it is not installed,
    /// ask the user, then call download_image with cmdline-tools;latest. Ends after 10 minutes at most.
    #[tool(annotations(open_world_hint = true, destructive_hint = true))]
    async fn android_cli(&self, Parameters(p): Parameters<AndroidCli>) -> Result<String, String> {
        text(
            async {
                if let Some(device) = &p.device {
                    self.with(device, |_| Ok(())).await?;
                }
                let mut command = crate::android::command(&Store::open()?, &p.args, true)?;
                if let Some(folder) = &p.folder {
                    if !Path::new(folder).is_absolute() {
                        bail!("folder must be a full path");
                    }
                    command.current_dir(folder);
                }
                let mut command = tokio::process::Command::from(command);
                let out = command.stdin(std::process::Stdio::null()).kill_on_drop(true).output();
                let out = tokio::time::timeout(Duration::from_secs(600), out).await;
                let out = out.context("The command did not end within 10 minutes")??;
                let end = |bytes: &[u8]| {
                    let text = String::from_utf8_lossy(bytes);
                    let long = text.chars().count().saturating_sub(MOST_TEXT);
                    let cut = if long > 0 { format!("[{long} characters left out]\n") } else { String::new() };
                    cut + &text.chars().skip(long).collect::<String>()
                };
                Ok(json!({"exit_code": out.status.code(), "output": end(&out.stdout), "errors": end(&out.stderr)}))
            }
            .await,
        )
    }

    /// Switch a running device to phone, foldable, tablet or desktop.
    #[tool]
    async fn set_layout(&self, Parameters(p): Parameters<SetLayout>) -> Result<String, String> {
        text(
            async {
                let layout = engine::layout_number(&p.layout)?;
                self.control(&p.device).await?.set_layout(layout).await?;
                Ok(json!({"layout": LAYOUTS[layout].name}))
            }
            .await,
        )
    }

    /// Install an APK file on a running device.
    #[tool]
    async fn install_apk(&self, Parameters(p): Parameters<InstallApk>) -> Result<String, String> {
        text(self.adb(&p.device, vec!["install".into(), "-r".into(), p.path]).await.map(|o| json!(o.trim())))
    }

    /// Take a screenshot of a running device.
    #[tool(annotations(read_only_hint = true))]
    async fn screenshot(&self, Parameters(p): Parameters<Name>) -> Result<CallToolResult, String> {
        let png = async { self.control(&p.device).await?.screenshot().await }.await.map_err(|e| format!("{e:#}"))?;
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        Ok(CallToolResult::success(vec![ContentBlock::image(data, "image/png")]))
    }

    /// Tap, swipe, type text or press a key on a running device. Give one of them, or several that run in this order.
    #[tool]
    async fn tap_swipe_type(&self, Parameters(p): Parameters<Input>) -> Result<String, String> {
        text(
            async {
                let mut c = self.control(&p.device).await?;
                match (p.tap, p.swipe_to) {
                    (Some([x, y]), Some([x2, y2])) => c.swipe((x, y), (x2, y2)).await?,
                    (Some([x, y]), None) => {
                        c.touch(x, y, true).await?;
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        c.touch(x, y, false).await?;
                    }
                    (None, Some(_)) => bail!("swipe_to needs tap as its start"),
                    (None, None) => {}
                }
                if let Some(t) = &p.text {
                    c.text(t).await?;
                }
                if let Some(k) = &p.key {
                    c.key(k).await?;
                }
                Ok(json!("done"))
            }
            .await,
        )
    }

    /// List the elements on the screen: text, id, description, states and bounds [left, top, right, bottom]. Faster to
    /// understand than a screenshot. Games and videos draw without elements; use screenshot there.
    #[tool(annotations(read_only_hint = true))]
    async fn read_screen(&self, Parameters(p): Parameters<Name>) -> Result<String, String> {
        let elements = self.with(&p.device, ui::screen).await;
        text(elements.map(|all| json!(all.iter().map(ui::Element::json).collect::<Vec<_>>())))
    }

    /// Wait for an element by text, id or description, then tap its middle. Works in every rotation and layout.
    #[tool]
    async fn tap_element(&self, Parameters(p): Parameters<TapElement>) -> Result<String, String> {
        let (device, wanted, limit) = p.find.split();
        let tapped = self.with(&device, move |r| ui::tap(r, &wanted, p.number, p.long, limit)).await;
        text(tapped.map(|e| json!({"tapped": e.json()})))
    }

    /// Wait until an element is on the screen, or with gone until it has left. Fails with the texts on the screen.
    #[tool(annotations(read_only_hint = true))]
    async fn wait_for_element(&self, Parameters(p): Parameters<WaitElement>) -> Result<String, String> {
        let (device, wanted, limit) = p.find.split();
        let found = self.with(&device, move |r| ui::wait(r, &wanted, p.gone, limit)).await;
        text(found.map(|all| match p.gone {
            true => json!("gone"),
            false => json!({"found": all.iter().map(ui::Element::json).collect::<Vec<_>>()}),
        }))
    }

    /// Save the whole device under a name, go back to such a moment, or list them.
    #[tool(annotations(destructive_hint = true))]
    async fn snapshot(&self, Parameters(p): Parameters<Snapshot>) -> Result<String, String> {
        let work = move |r: &Running| {
            let known = r.snapshots();
            if matches!(p.action, SnapshotAction::List) {
                return Ok(json!(known));
            }
            let name = p.name.filter(|n| valid_name(n) && n != engine::QUICK).context("Give a valid name")?;
            if matches!(p.action, SnapshotAction::Save) {
                engine::emu(r, &["avd", "snapshot", "save", &name])?;
                return Ok(json!({"saved": name}));
            }
            if !known.contains(&name) {
                bail!("There is no snapshot {name}. There are: {}", known.join(", "));
            }
            engine::load_snapshot(r, &name)?;
            Ok(json!({"loaded": name}))
        };
        text(self.with(&p.device, work).await)
    }

    /// Read why apps crashed or stopped answering, newest first, with the stack trace.
    #[tool(annotations(read_only_hint = true))]
    async fn read_crashes(&self, Parameters(p): Parameters<ReadCrashes>) -> Result<String, String> {
        let work = move |r: &Running| ui::crashes(r, p.package.as_deref(), p.most.unwrap_or(5));
        text(self.with(&p.device, work).await.map(|all| json!(all)))
    }

    /// Take the device offline or online, or change the speed and the signal of its mobile network.
    #[tool]
    async fn set_network(&self, Parameters(p): Parameters<SetNetwork>) -> Result<String, String> {
        let work = move |r: &Running| {
            if p.speed.as_ref().is_some_and(|s| !engine::SPEEDS.iter().any(|(word, _)| word == s)) {
                bail!("Use full, lte, hsdpa, umts, edge or gsm as the speed");
            }
            if p.signal.is_some_and(|s| s > 4) {
                bail!("The signal goes from 0 to 4");
            }
            if let Some(online) = p.online {
                engine::set_online(r, online)?;
            }
            if let Some(speed) = &p.speed {
                engine::emu(r, &["network", "speed", speed])?;
            }
            if let Some(signal) = p.signal {
                engine::emu(r, &["gsm", "signal-profile", &signal.to_string()])?;
            }
            Ok(json!("done"))
        };
        text(self.with(&p.device, work).await)
    }

    /// Tell the device where it is.
    #[tool]
    async fn set_location(&self, Parameters(p): Parameters<SetLocation>) -> Result<String, String> {
        let work = move |r: &Running| {
            if !(-90.0..=90.0).contains(&p.latitude) || !(-180.0..=180.0).contains(&p.longitude) {
                bail!("The latitude goes from -90 to 90 and the longitude from -180 to 180");
            }
            engine::set_place(r, p.latitude, p.longitude, p.altitude)?;
            Ok(json!({"latitude": p.latitude, "longitude": p.longitude}))
        };
        text(self.with(&p.device, work).await)
    }

    /// Read the newest lines of logcat from a running device.
    #[tool(annotations(read_only_hint = true))]
    async fn read_logs(&self, Parameters(p): Parameters<ReadLogs>) -> Result<String, String> {
        let filter: Vec<&str> = p.filter.iter().flat_map(|f| f.split_whitespace()).collect();
        if !filter.iter().all(|f| is_log_filter(f)) {
            return Err("A filter looks like `MyApp:D *:S`".into());
        }
        let args = ["logcat", "-d"].into_iter().chain(filter).map(String::from).collect();
        let log = self.adb(&p.device, args).await.map_err(|e| format!("{e:#}"))?;
        // `logcat -t` counts lines before it filters, so the newest lines are taken here.
        let lines: Vec<&str> = log.lines().collect();
        Ok(lines[lines.len().saturating_sub(p.lines.unwrap_or(200) as usize)..].join("\n"))
    }

    /// Ask the user to delete a device with all its data. Nothing is deleted until the user clicks Delete in Forma.
    #[tool]
    async fn delete_device(&self, Parameters(p): Parameters<Name>) -> Result<String, String> {
        text((|| {
            Store::open()?.request_delete(&p.device)?;
            Ok(json!("The user must confirm this in the Forma window"))
        })())
    }
}

#[tool_handler]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(INSTRUCTIONS)
    }
}

#[tokio::main]
pub async fn run() -> Result<()> {
    let server = Server::default();
    let used = server.used.clone();
    std::thread::spawn(move || watch(&used));
    server.serve(rmcp::transport::stdio()).await?.waiting().await?;
    Ok(())
}

/// The device's shell reads the filter, so only plain `Tag:Level` words may reach it.
fn is_log_filter(word: &str) -> bool {
    !word.starts_with('-') && word.chars().all(|c| c.is_alphanumeric() || "_.:*-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::{Mode, wants_window};

    #[test]
    fn a_window_is_the_default_on_a_desktop() {
        assert!(wants_window(None, false, true).unwrap());
        assert!(!wants_window(None, false, false).unwrap(), "a server has no desktop");
        assert!(!wants_window(None, true, true).unwrap(), "a device that runs stays as it is");
        assert!(!wants_window(Some(Mode::Headless), false, true).unwrap());
        assert!(wants_window(Some(Mode::Window), true, true).unwrap());
        assert!(wants_window(Some(Mode::Window), false, false).is_err());
    }

    #[test]
    fn log_filter_takes_only_tags() {
        assert!("MyApp:D *:S com.example.app:V".split(' ').all(super::is_log_filter));
        assert!(!["-c", ";reboot", "$(id)", "a|b"].into_iter().any(super::is_log_filter));
    }
}

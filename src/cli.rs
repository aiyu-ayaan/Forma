//! The command line. It takes the options of Google's `emulator`: Forma acts on a few and hands the rest to the engine.

use crate::engine::{self, Control, Running};
use crate::spec::{self, Spec};
use crate::store::{Store, capture_file};
use crate::{APP, TITLE, android, app, mcp, update, window};
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

const HELP: &str = "\
Forma runs Android devices in their own window.

  forma                   start your default device
  forma start NAME        start another device
  forma list              show your devices
  forma stop [NAME]       save and stop a device
  forma reset [COPY]      take a throwaway copy back to where it began, under the same name; its window closes
  forma pause [COPY]      stop its processor; the next command for it continues it, and so does `forma resume`
  forma screenshot        save a picture of the screen
  forma record            record a video with sound until Ctrl+C, at most 4 hours
  forma scan [FOLDER]     find images and devices that are already on a drive and add them
  forma init              write a first forma.toml: a device as code, with its apps, files and settings
  forma plan [FILE]       show what `up` would change
  forma up [FILE]         create the device of forma.toml, start it and apply what changed; then return
  forma down [FILE]       stop that device and its copies
  forma app               open the window with devices, downloads and settings
  forma mcp               let an AI client control Forma
  forma update            get the newest Forma

The command runs as long as the device. Ctrl+C saves the state and stops the device.
Press it again to return at once and let the device finish alone.

Options for the start:
  --window                show the device in a window (default); also for one that runs headless
  --headless              no window, for scripts and AI agents
  --quick-boot            continue from the saved state and save it at the stop, whatever the settings say
  --cold-boot             boot Android fresh this time; the state is still saved at the stop
  --no-snapshot           boot fresh and do not save the state
  --copy                  start a throwaway copy: it begins at the saved state, changes nothing on the device and
                          is gone at the stop. Turn copies on in Settings first. Several copies can run at once, but not beside the device itself
  --from SNAPSHOT         with --copy: begin at this snapshot. Copies that run together need the same one
  --wipe-data             delete all apps and files of the device first; asks before

Google's Android CLI, an optional download for AI agents:
  forma android-setup     download it, or update it; --accept-licence as for `up`
  forma android ARGS      run it, for example `forma android docs search widgets` or `forma android --help`

Options for up:
  --headless              no window, for scripts, CI and AI agents
  --copies N              start N throwaway copies of the finished device instead of the device
  --accept-licence        accept Google's licence for the download, for computers without a desktop

Options for screenshot and record (a NAME chooses the device if several run):
  -o FILE                 where to save it; otherwise in your Pictures or Videos folder
  --time-limit SECONDS    record: finish by itself

Other options:
  --version, --help

Environment:
  FORMA_DEVICE=NAME       the device that `forma` starts, instead of the default one

The options of Google's `emulator` work too: -avd NAME, @NAME, -list-avds, -no-window, -no-snapshot-load,
-no-snapshot-save, -memory 4096, -cores 4, -gpu host, -port 5556, -verbose and the rest.
`forma -help-all` lists them.
";

#[derive(Debug, PartialEq)]
enum Command {
    /// No argument at all.
    Plain,
    Manager,
    Mcp,
    Help,
    Version,
    List,
    /// Without a folder: the ones from the settings.
    Scan(Option<PathBuf>),
    /// Without a name: the only device that runs.
    Stop(Option<String>),
    Start(Start),
    Reset(Option<String>),
    Pause(Option<String>),
    Resume(Option<String>),
    Update,
    AndroidSetup {
        accept: bool,
    },
    Android(Vec<String>),
    Init,
    Plan(PathBuf),
    Up(Up),
    Down(PathBuf),
    Screenshot(Capture),
    Record(Capture),
    /// Only options for the engine and no device, for example `-accel-check`.
    Engine(Vec<String>),
}

#[derive(Debug, Default, PartialEq)]
struct Up {
    file: PathBuf,
    headless: bool,
    copies: Option<usize>,
    accept: bool,
}

fn parse_up(mut args: impl Iterator<Item = String>) -> Result<Up> {
    let mut up = Up { file: spec::FILE.into(), ..Default::default() };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-headless" | "-no-window" => up.headless = true,
            "-window" => up.headless = false,
            "-accept-licence" | "-accept-license" => up.accept = true,
            "-copies" => {
                let count = args.next().and_then(|n| n.parse().ok()).filter(|n| *n > 0);
                up.copies = Some(count.context("--copies needs a number")?);
            }
            _ if arg.starts_with('-') => bail!("Unknown option {arg}. See `{APP} --help`"),
            _ => up.file = arg.into(),
        }
    }
    Ok(up)
}

#[derive(Debug, Default, PartialEq)]
struct Capture {
    name: Option<String>,
    file: Option<PathBuf>,
    seconds: Option<u64>,
}

fn parse_capture(mut args: impl Iterator<Item = String>) -> Result<Capture> {
    let mut c = Capture::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" => c.file = Some(args.next().context("-o needs a file")?.into()),
            "-time-limit" => {
                let seconds = args.next().and_then(|s| s.parse().ok()).filter(|s| *s > 0);
                c.seconds = Some(seconds.context("--time-limit needs a number of seconds")?);
            }
            _ if arg.starts_with('-') || c.name.is_some() => bail!("Unknown option {arg}. See `{APP} --help`"),
            _ => c.name = Some(arg),
        }
    }
    Ok(c)
}

#[derive(Debug, Default, PartialEq)]
struct Start {
    /// Empty for the default device.
    name: String,
    no_window: bool,
    no_snapshot: bool,
    quick: bool,
    wipe: bool,
    copy: bool,
    engine: Vec<String>,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Command> {
    // The emulator uses one dash, most other programs use two.
    let one_dash = |a: String| if a.starts_with("--") { a[1..].to_string() } else { a };
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|a| a == "android") {
        // Google's program reads its own options.
        return Ok(Command::Android(args.skip(1).collect()));
    }
    let mut args = args.map(one_dash).peekable();
    let mut start = Start::default();
    let asked = args.peek().is_some_and(|a| a == "start");
    match args.peek().map(String::as_str) {
        None => return Ok(Command::Plain),
        Some("app") => return Ok(Command::Manager),
        Some("mcp") => return Ok(Command::Mcp),
        Some("help") => return Ok(Command::Help),
        Some("list") => return Ok(Command::List),
        Some("scan") => return Ok(Command::Scan(args.nth(1).map(PathBuf::from))),
        Some("stop") => return Ok(Command::Stop(args.nth(1))),
        Some("reset") => return Ok(Command::Reset(args.nth(1))),
        Some("pause") => return Ok(Command::Pause(args.nth(1))),
        Some("resume") => return Ok(Command::Resume(args.nth(1))),
        Some("update") => return Ok(Command::Update),
        Some("android-setup") => {
            let accept = match args.nth(1).as_deref() {
                None => false,
                Some("-accept-licence" | "-accept-license") => true,
                Some(other) => bail!("android-setup does not know {other}"),
            };
            return Ok(Command::AndroidSetup { accept });
        }
        Some("init") => return Ok(Command::Init),
        Some("plan") => return Ok(Command::Plan(parse_up(args.skip(1))?.file)),
        Some("down") => return Ok(Command::Down(parse_up(args.skip(1))?.file)),
        Some("up") => return Ok(Command::Up(parse_up(args.skip(1))?)),
        Some("screenshot") => {
            let c = parse_capture(args.skip(1))?;
            if c.seconds.is_some() {
                bail!("--time-limit is for `record`");
            }
            return Ok(Command::Screenshot(c));
        }
        Some("record") => return Ok(Command::Record(parse_capture(args.skip(1))?)),
        Some("start") => {
            args.next();
            start.name = args.next_if(|a| !a.starts_with(['-', '@'])).unwrap_or_default();
        }
        Some(word) if !word.starts_with(['-', '@']) => bail!("Unknown command {word}. See `forma -help`"),
        _ => {}
    }
    let mut from = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-help" | "-h" => return Ok(Command::Help),
            "-version" => return Ok(Command::Version),
            "-list-avds" => return Ok(Command::List),
            "-avd" => start.name = args.next().context("-avd needs the name of a device")?,
            "-no-window" | "-headless" => start.no_window = true,
            "-window" => start.no_window = false,
            "-no-snapshot" => start.no_snapshot = true,
            "-quick-boot" => start.quick = true,
            "-cold-boot" => start.engine.push("-no-snapshot-load".into()),
            "-wipe-data" => start.wipe = true,
            "-copy" => start.copy = true,
            "-read-only" => bail!("Use --copy, which also protects the data of the device"),
            "-from" => from = Some(args.next().context("--from needs the name of a snapshot")?),
            "-qemu" => {
                start.engine.push(arg);
                start.engine.extend(args.by_ref());
            }
            _ => match arg.strip_prefix('@') {
                Some(name) => start.name = name.into(),
                None if arg.starts_with("webcam") => {
                    bail!("Forma never opens the real webcam. Use `emulated` or `none`")
                }
                None => start.engine.push(arg),
            },
        }
    }
    if start.copy && (start.wipe || start.no_snapshot || start.quick) {
        bail!("A copy never changes the saved state or the data, so --copy stands without these options");
    }
    if let Some(name) = from {
        if !start.copy {
            bail!("--from is for --copy");
        }
        start.engine.extend(["-snapshot".into(), name]);
    }
    if start.quick && (start.no_snapshot || start.engine.iter().any(|o| o == "-no-snapshot-load")) {
        bail!("Choose either --quick-boot or a fresh boot");
    }
    if !start.name.is_empty() {
        return Ok(Command::Start(start));
    }
    if start.wipe {
        bail!("Which device? -wipe-data needs `-avd NAME`");
    }
    if asked || start.engine.is_empty() || start.no_window || start.no_snapshot || start.quick || start.copy {
        return Ok(Command::Start(start));
    }
    Ok(Command::Engine(start.engine))
}

pub fn run() -> Result<()> {
    match parse(std::env::args().skip(1))? {
        Command::Plain => {
            // A double click has no terminal, and without a device there is nothing to start.
            if std::io::stdin().is_terminal() && Store::open()?.default_device().is_some() {
                start(Start::default())
            } else {
                manager()
            }
        }
        Command::Manager => manager(),
        Command::Mcp => mcp::run(),
        Command::Help => print(&HELP.replace("forma", APP)),
        Command::Version => {
            let engine = Store::open()?.installed_revision("emulator").unwrap_or("not installed".into());
            print(&format!("{TITLE} {}\nAndroid Emulator engine {engine}\n", env!("CARGO_PKG_VERSION")))
        }
        Command::Scan(folder) => {
            let store = Store::open()?;
            let folders =
                folder.map_or(vec![store.settings.images_dir.clone(), store.settings.devices_dir.clone()], |f| vec![f]);
            let mut found = Vec::new();
            for folder in folders {
                found.extend(store.scan(&folder)?);
            }
            print(&if found.is_empty() { "Nothing new\n".into() } else { found.join("\n") + "\n" })
        }
        Command::List => print(&Store::open()?.devices().iter().map(|d| format!("{}\n", d.name)).collect::<String>()),
        Command::Stop(name) => {
            let running = the_running(name)?;
            eprintln!("{} {}", if running.is_copy() { "Stopping" } else { "Saving and stopping" }, running.name);
            engine::stop(&running)
        }
        Command::Engine(args) => {
            let status = engine::command(&Store::open()?)?.args(args).status()?;
            std::process::exit(status.code().unwrap_or(1))
        }
        Command::Reset(name) => engine::reset(&the_running(name)?),
        Command::Pause(name) => engine::pause(&the_running(name)?),
        Command::Resume(name) => engine::wake(&the_running(name)?),
        Command::Update => {
            let Some(new) = update::check()?.update else {
                println!("Forma {} is the newest version", update::VERSION);
                return Ok(());
            };
            println!("Forma {} replaces {}", new.version, update::VERSION);
            update::install(&Store::open()?, &new, &Default::default())
        }
        Command::AndroidSetup { accept } => {
            let mut store = Store::open()?;
            spec::download(&mut store, android::ID, accept, &|line| eprintln!("{line}"))?;
            println!("Google's Android CLI {}", android::version(&store).unwrap_or_default());
            Ok(())
        }
        Command::Android(args) => {
            let status = android::command(&Store::open()?, &args, false)?.status()?;
            std::process::exit(status.code().unwrap_or(1))
        }
        Command::Init => {
            // Never over a file that is there.
            let mut file =
                std::fs::File::create_new(spec::FILE).with_context(|| format!("Cannot create {}", spec::FILE))?;
            file.write_all(spec::TEMPLATE.as_bytes())?;
            print(&format!("Wrote {}. Edit it, then run `{APP} up`\n", spec::FILE))
        }
        Command::Plan(file) => {
            let changes = Spec::open(&file)?.plan(&Store::open()?)?;
            let lines: String = changes.iter().map(|c| format!("{c}\n")).collect();
            print(if lines.is_empty() { "Nothing to change\n" } else { &lines })
        }
        Command::Up(up) => {
            let spec = Spec::open(&up.file)?;
            let mut store = Store::open()?;
            // Progress goes to stderr, so that a script reads only the devices.
            let tell = |line: &str| eprintln!("{line}");
            spec::download(&mut store, &spec.image, up.accept, &tell)?;
            let started = spec.run(&store, up.copies, up.headless || !engine::has_screen(), &tell)?;
            print(&started.iter().map(|r| format!("{} {}\n", r.name, r.serial)).collect::<String>())
        }
        Command::Down(file) => {
            let stopped = Spec::open(&file)?.down(&Store::open()?)?;
            print(&stopped.iter().map(|name| format!("Stopped {name}\n")).collect::<String>())
        }
        Command::Start(s) => start(s),
        Command::Screenshot(c) => {
            let running = the_running(c.name)?;
            engine::wake(&running)?;
            let file = c.file.unwrap_or_else(|| capture_file(&running.name, "png"));
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let png = runtime.block_on(async { Control::connect(&running).await?.screenshot().await })?;
            std::fs::write(&file, png).with_context(|| format!("Cannot write {}", file.display()))?;
            print(&format!("{}\n", file.display()))
        }
        Command::Record(c) => record(c),
    }
}

fn the_running(name: Option<String>) -> Result<Running> {
    let store = Store::open()?;
    if let Some(name) = name {
        return engine::find(&store, &name);
    }
    match &engine::running(&store.devices())[..] {
        [] => bail!("No device is running"),
        [one] => Ok(one.clone()),
        many => {
            let names: Vec<_> = many.iter().map(|r| r.name.as_str()).collect();
            bail!("Several devices are running. Add a name: {}", names.join(", "))
        }
    }
}

fn record(c: Capture) -> Result<()> {
    let running = the_running(c.name)?;
    let file = c.file.unwrap_or_else(|| capture_file(&running.name, "webm"));
    if file.extension().is_none_or(|e| e != "webm") {
        bail!("The video is WebM, so the file name must end in .webm");
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        // Before the start, so an early Ctrl+C cannot leave the recording on.
        let mut signals = Signals::new()?;
        running.record(&file)?;
        eprintln!("Recording {}. Press Ctrl+C to finish", running.name);
        let limit = tokio::time::sleep(Duration::from_secs(c.seconds.unwrap_or(4 * 3600)));
        // The window can finish the recording too, and it also ends with the device.
        let elsewhere = async {
            while running.recording() && running.alive() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        tokio::select! { _ = signals.next() => {}, _ = limit => {}, _ = elsewhere => {} }
        anyhow::Ok(())
    })?;
    running.finish_recording()?;
    print(&format!("{}\n", file.display()))
}

/// Unlike `print!` this does not panic when the reader is gone, as in `forma -list-avds | head -1`.
fn print(text: &str) -> Result<()> {
    let _ = std::io::stdout().write_all(text.as_bytes());
    Ok(())
}

fn manager() -> Result<()> {
    if let Err(e) = install() {
        eprintln!("The command and the menu entry could not be installed: {e:#}");
    }
    app::run()
}

fn start(mut s: Start) -> Result<()> {
    let mut store = Store::open()?;
    if s.name.is_empty() {
        s.name = std::env::var("FORMA_DEVICE").unwrap_or_default();
    }
    if s.name.is_empty() {
        s.name = store
            .default_device()
            .with_context(|| format!("There is no device yet. Create one with `{APP} app`"))?
            .name;
    }
    // Kept until the end, so that no other copy takes the port.
    let mut _port = None;
    if s.copy {
        engine::check_snapshot(&store, &s.name, &s.engine)?;
        let (name, port) = engine::new_copy(&store, &s.name)?;
        (s.name, _port) = (name, Some(port));
    }
    store.device(engine::split_copy(&s.name).0)?;
    if engine::find(&store, &s.name).is_ok() {
        if s.no_window {
            bail!("{} is already running", s.name);
        }
        if s.wipe || s.no_snapshot || !s.engine.is_empty() {
            bail!("{} is already running, and options count only at the start. Stop it first", s.name);
        }
    }
    if s.wipe {
        confirm_wipe(&s.name)?;
        s.engine.insert(0, "-wipe-data".into());
    }
    store.settings.save_state = s.quick || store.settings.save_state && !s.no_snapshot;
    stop_on_interrupt(store.clone(), s.name.clone())?;
    follow_log(&store, &s.name);
    if !s.no_window {
        return window::run(store, &s.name, s.engine);
    }
    let running = engine::start(&store, &s.name, true, &s.engine)?;
    eprintln!("{} runs as {}. Press Ctrl+C to stop it", running.name, running.serial);
    wait_until_gone(&running);
    engine::check_end(&s.name, &store.log_file(&s.name))
}

/// The file that starts Forma. An AppImage runs from a mount that is gone afterwards, so there it is the AppImage.
pub fn program() -> std::io::Result<PathBuf> {
    let mut exe = std::env::current_exe()?;
    // Linux says so after an update replaced the file of a program that still runs.
    if let Some(path) = exe.to_str().and_then(|e| e.strip_suffix(" (deleted)")) {
        exe = path.into();
    }
    Ok(outside(exe, std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR")))
}

/// The variables also reach programs that another AppImage starts, so they count only for a program inside the mount.
fn outside(exe: PathBuf, image: Option<OsString>, mount: Option<OsString>) -> PathBuf {
    match (image, mount) {
        (Some(image), Some(mount)) if exe.starts_with(&mount) => image.into(),
        _ => exe,
    }
}

/// Puts `forma` on the PATH and into the app menu at the first start, so no further step is needed.
/// shortcut: Linux only, the Windows installer has to do this there.
#[cfg(unix)]
fn install() -> Result<()> {
    // A second setup, for example a test, must not take over the command.
    if std::env::var_os("FORMA_CONFIG_DIR").is_some() {
        return Ok(());
    }
    let exe = program()?;
    // A package brings its own menu entry and command.
    if exe.starts_with("/usr") {
        return Ok(());
    }
    let base = directories::BaseDirs::new().context("No home folder found")?;
    menu_entry(base.data_dir(), &exe)?;
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let installed = std::env::split_paths(&paths).any(|d| d.join(APP).is_file());
    match base.executable_dir().filter(|_| !installed) {
        Some(dir) => link(dir, &exe),
        None => Ok(()),
    }
}

/// Writes the entry only while there is none or its program is gone.
#[cfg(unix)]
fn menu_entry(data: &Path, exe: &Path) -> Result<()> {
    let file = data.join(format!("applications/{APP}.desktop"));
    let old = crate::store::read_ini(&file);
    if file.exists() && old.get("TryExec").is_none_or(|p| Path::new(p).is_file()) {
        return Ok(());
    }
    let icon = data.join(format!("icons/hicolor/512x512/apps/{APP}.png"));
    for f in [&file, &icon] {
        std::fs::create_dir_all(f.parent().expect("both have a folder"))?;
    }
    std::fs::write(&icon, include_bytes!("../assets/logo/kit/icon-512.png"))?;
    // The full path of the icon: a desktop finds a name only after its icon cache was renewed.
    let (exe, icon) = (exe.display(), icon.display());
    std::fs::write(
        file,
        format!(
            "[Desktop Entry]\nType=Application\nName={TITLE}\nComment=Run Android devices in their own window\n\
             TryExec={exe}\nExec=\"{exe}\" app\nIcon={icon}\nStartupWMClass={APP}\nCategories=Development;Emulator;\n"
        ),
    )?;
    Ok(())
}

#[cfg(not(unix))]
fn install() -> Result<()> {
    Ok(())
}

/// Links `forma` in `dir` to the program. Replaces only a link that leads nowhere, never a file.
#[cfg(unix)]
fn link(dir: &Path, exe: &Path) -> Result<()> {
    let link = dir.join(APP);
    if link.exists() {
        return Ok(());
    }
    if link.is_symlink() {
        std::fs::remove_file(&link)?;
    }
    std::fs::create_dir_all(dir)?;
    std::os::unix::fs::symlink(exe, &link).with_context(|| format!("Cannot create {}", link.display()))
}

pub fn wait_until_gone(running: &Running) {
    while running.alive() {
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn confirm_wipe(name: &str) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("-wipe-data deletes all apps and files, so it asks in a terminal first");
    }
    eprint!("Delete all apps and files on {name}? This cannot be undone. [y/N] ");
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !answer.trim().eq_ignore_ascii_case("y") {
        bail!("Nothing was deleted");
    }
    Ok(())
}

/// Ctrl+C saves and stops the device before the command ends. This does not depend on the window, which gets no
/// time to draw while it is minimized.
fn stop_on_interrupt(store: Store, name: String) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut signals = {
        let _inside = runtime.enter();
        Signals::new()?
    };
    std::thread::spawn(move || {
        runtime.block_on(signals.next());
        eprintln!("\nSaving and stopping {name}. Press Ctrl+C again to return at once");
        std::thread::spawn(move || {
            // Right after the start the engine does not answer yet.
            let result = (0..1200)
                .find_map(|_| {
                    engine::GIVE_UP.store(true, std::sync::atomic::Ordering::Relaxed);
                    let found = engine::find(&store, &name).ok();
                    if found.is_none() {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    found
                })
                .map_or(Ok(()), |r| engine::stop(&r));
            if let Err(e) = &result {
                eprintln!("Error: {e:#}");
            }
            std::process::exit(result.is_err().into());
        });
        runtime.block_on(signals.next());
        std::process::exit(130);
    });
    Ok(())
}

#[cfg(unix)]
struct Signals(tokio::signal::unix::Signal, tokio::signal::unix::Signal);

#[cfg(unix)]
impl Signals {
    fn new() -> Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self(signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?))
    }

    async fn next(&mut self) {
        tokio::select! { _ = self.0.recv() => {}, _ = self.1.recv() => {} }
    }
}

#[cfg(windows)]
struct Signals(tokio::signal::windows::CtrlC);

#[cfg(windows)]
impl Signals {
    fn new() -> Result<Self> {
        Ok(Self(tokio::signal::windows::ctrl_c()?))
    }

    async fn next(&mut self) {
        self.0.recv().await;
    }
}

/// Prints what the engine writes from now on. The engine itself writes to a file, so it survives this process.
fn follow_log(store: &Store, name: &str) {
    let path = store.log_file(name);
    let mut seen = std::fs::metadata(&path).map_or(0, |m| m.len());
    std::thread::spawn(move || {
        loop {
            if let Ok(mut file) = std::fs::File::open(&path) {
                // A new start empties the file.
                if file.metadata().is_ok_and(|m| m.len() < seen) {
                    seen = 0;
                }
                let mut text = Vec::new();
                if file.seek(SeekFrom::Start(seen)).is_ok() && file.read_to_end(&mut text).is_ok() {
                    seen += text.len() as u64;
                    let _ = std::io::stdout().write_all(&text);
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &str) -> Result<Command> {
        parse(line.split_whitespace().map(String::from))
    }

    #[test]
    fn reads_the_options_of_the_emulator() {
        assert_eq!(read("app").unwrap(), Command::Manager);
        assert_eq!(read("").unwrap(), Command::Plain);
        assert!(matches!(read("-headless").unwrap(), Command::Start(s) if s.name.is_empty() && s.no_window));
        assert_eq!(read("-list-avds").unwrap(), Command::List);
        assert_eq!(read("stop one").unwrap(), Command::Stop(Some("one".into())));
        assert_eq!(read("list").unwrap(), Command::List);
        assert_eq!(read("reset one~5556").unwrap(), Command::Reset(Some("one~5556".into())));
        let up = Up { file: "a.toml".into(), headless: true, copies: Some(2), accept: false };
        assert_eq!(read("up a.toml --copies 2 --headless").unwrap(), Command::Up(up));
        assert_eq!(read("android-setup --accept-licence").unwrap(), Command::AndroidSetup { accept: true });
        let docs = ["docs", "search", "--help"].map(String::from).into();
        assert_eq!(read("android docs search --help").unwrap(), Command::Android(docs));
        assert_eq!(read("update").unwrap(), Command::Update);
        assert_eq!(read("plan").unwrap(), Command::Plan(spec::FILE.into()));
        let capture = Capture { name: Some("one".into()), file: Some("a.webm".into()), seconds: Some(5) };
        assert_eq!(read("record one -o a.webm --time-limit 5").unwrap(), Command::Record(capture));
        let port = Start { engine: vec!["-port".into(), "5560".into()], ..Default::default() };
        assert_eq!(read("start -port 5560").unwrap(), Command::Start(port), "the default device");
        let cold = Start { name: "one".into(), engine: vec!["-no-snapshot-load".into()], ..Default::default() };
        assert_eq!(read("start one --cold-boot").unwrap(), Command::Start(cold));
        let copy = Start { name: "one".into(), copy: true, ..Default::default() };
        assert_eq!(read("start one --copy").unwrap(), Command::Start(copy));
        let from = Start { copy: true, engine: vec!["-snapshot".into(), "a".into()], ..Default::default() };
        assert_eq!(read("--copy --from a").unwrap(), Command::Start(from));
        assert!(read("start one --from a").is_err() && read("start one --copy --wipe-data").is_err());
        assert_eq!(read("--quick-boot").unwrap(), Command::Start(Start { quick: true, ..Default::default() }));
        assert!(read("--quick-boot --cold-boot").is_err());
        assert_eq!(read("scan").unwrap(), Command::Scan(None));
        assert_eq!(read("scan /data").unwrap(), Command::Scan(Some("/data".into())));
        assert_eq!(read("screenshot").unwrap(), Command::Screenshot(Capture::default()));
        assert_eq!(read("stop").unwrap(), Command::Stop(None));
        let named = Start { name: "one".into(), no_window: true, ..Default::default() };
        assert_eq!(read("start one --headless").unwrap(), Command::Start(named));
        assert_eq!(read("start --window").unwrap(), Command::Start(Start::default()));
        assert_eq!(read("-accel-check").unwrap(), Command::Engine(vec!["-accel-check".into()]));
        let expected = Start {
            name: "one".into(),
            no_window: true,
            no_snapshot: true,
            engine: ["-memory", "4096", "-qemu", "-avd", "@x"].map(String::from).into(),
            ..Default::default()
        };
        for line in ["-avd one -no-window -no-snapshot -memory 4096", "-memory 4096 -no-snapshot @one -headless"] {
            let expected = Start { engine: expected.engine.clone(), name: "one".into(), ..expected };
            assert_eq!(read(&format!("{line} -qemu -avd @x")).unwrap(), Command::Start(expected));
        }
    }

    #[cfg(unix)]
    #[test]
    fn installs_the_command_without_replacing_a_file() {
        let root = std::env::temp_dir().join(format!("forma-link-{}", std::process::id()));
        let (dir, exe) = (root.join("bin"), root.join("program"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&exe, "new").unwrap();
        link(&dir, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(APP)).unwrap(), "new");
        std::fs::remove_file(dir.join(APP)).unwrap();
        std::os::unix::fs::symlink(root.join("moved"), dir.join(APP)).unwrap();
        link(&dir, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(APP)).unwrap(), "new", "a dead link is replaced");
        std::fs::remove_file(dir.join(APP)).unwrap();
        std::fs::write(dir.join(APP), "foreign").unwrap();
        link(&dir, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(APP)).unwrap(), "foreign");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn installs_the_appimage_and_not_its_mount() {
        let find = |exe: &str| outside(exe.into(), Some("/home/a/Forma.AppImage".into()), Some("/tmp/.mount_F".into()));
        assert_eq!(find("/tmp/.mount_F/usr/bin/forma"), Path::new("/home/a/Forma.AppImage"));
        assert_eq!(find("/home/a/forma"), Path::new("/home/a/forma"), "started by another AppImage");
    }

    #[cfg(unix)]
    #[test]
    fn menu_entry_names_an_icon_that_exists() {
        let root = std::env::temp_dir().join(format!("forma-menu-{}", std::process::id()));
        menu_entry(&root, Path::new("/opt/forma")).unwrap();
        let entry = crate::store::read_ini(&root.join(format!("applications/{APP}.desktop")));
        assert!(Path::new(&entry["Icon"]).is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_what_it_cannot_run() {
        for bad in [
            "begin",
            "up --copies 0",
            "@one -read-only",
            "up --wipe-data",
            "record one two",
            "record --time-limit x",
            "screenshot -time-limit 5",
            "screenshot -o",
            "-avd",
            "-wipe-data -verbose",
            "@one -camera-back webcam0",
        ] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
    }
}

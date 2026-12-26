//! The command line. It takes the options of Google's `emulator`: Forma acts on a few and hands the rest to the engine.

use crate::engine::{self, Running};
use crate::store::Store;
use crate::{app, mcp, window};
use anyhow::{Context, Result, bail};
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::time::Duration;

const HELP: &str = "\
Forma runs Android devices in their own window.

Usage:
  forma                       open the list of devices and settings
  forma -avd NAME [options]   start a device and open its window
  forma @NAME [options]       the same, shorter
  forma -list-avds            list the devices
  forma stop NAME             save the state of a device and stop it
  forma mcp                   run the MCP server on standard input and output

The command runs as long as the device. Ctrl+C saves the state and stops the device.
A second Ctrl+C returns at once and lets the engine finish alone.

Options:
  -headless, -no-window       start without a window, for scripts and AI agents
  -no-snapshot                boot fresh and do not save the state
  -no-snapshot-load           boot fresh, but save the state at the end
  -no-snapshot-save           drop everything that changes in this run
  -wipe-data                  delete all apps and files of the device first; asks before
  -version                    print the versions of Forma and of the engine
  -help                       print this text

Every other option goes to Google's emulator engine as it is, for example
  -memory 4096   -cores 4   -gpu host   -port 5556   -dns-server 1.1.1.1   -verbose
See https://developer.android.com/studio/run/emulator-commandline or `forma -help-all`.
";

#[derive(Debug, PartialEq)]
enum Command {
    Manager,
    Mcp,
    Help,
    Version,
    List,
    Stop(String),
    Start(Start),
    /// Only options for the engine and no device, for example `-accel-check`.
    Engine(Vec<String>),
}

#[derive(Debug, Default, PartialEq)]
struct Start {
    name: String,
    no_window: bool,
    no_snapshot: bool,
    wipe: bool,
    engine: Vec<String>,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Command> {
    let mut args = args.into_iter().peekable();
    match args.peek().map(String::as_str) {
        None => return Ok(Command::Manager),
        Some("mcp") => return Ok(Command::Mcp),
        Some("stop") => return Ok(Command::Stop(args.nth(1).context("Which device? Use `forma stop NAME`")?)),
        Some(word) if !word.starts_with(['-', '@']) => bail!("Unknown command {word}. See `forma -help`"),
        _ => {}
    }
    let mut start = Start::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-help" | "--help" | "-h" => return Ok(Command::Help),
            "-version" | "--version" => return Ok(Command::Version),
            "-list-avds" => return Ok(Command::List),
            "-avd" => start.name = args.next().context("-avd needs the name of a device")?,
            "-no-window" | "-headless" => start.no_window = true,
            "-no-snapshot" => start.no_snapshot = true,
            "-wipe-data" => start.wipe = true,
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
    if !start.name.is_empty() {
        return Ok(Command::Start(start));
    }
    if start.engine.is_empty() || start.wipe {
        bail!("Which device? Use `forma -avd NAME`. `forma -list-avds` shows the names");
    }
    Ok(Command::Engine(start.engine))
}

pub fn run() -> Result<()> {
    match parse(std::env::args().skip(1))? {
        Command::Manager => app::run(),
        Command::Mcp => mcp::run(),
        Command::Help => print(HELP),
        Command::Version => {
            let engine = Store::open()?.installed_revision("emulator").unwrap_or("not installed".into());
            print(&format!("Forma {}\nAndroid Emulator engine {engine}\n", env!("CARGO_PKG_VERSION")))
        }
        Command::List => print(&Store::open()?.devices().iter().map(|d| format!("{}\n", d.name)).collect::<String>()),
        Command::Stop(name) => {
            let running = engine::find(&Store::open()?, &name)?;
            eprintln!("Stopping {name}");
            engine::stop(&running)
        }
        Command::Engine(args) => {
            let status = engine::command(&Store::open()?)?.args(args).status()?;
            std::process::exit(status.code().unwrap_or(1))
        }
        Command::Start(s) => start(s),
    }
}

/// Unlike `print!` this does not panic when the reader is gone, as in `forma -list-avds | head -1`.
fn print(text: &str) -> Result<()> {
    let _ = std::io::stdout().write_all(text.as_bytes());
    Ok(())
}

fn start(mut s: Start) -> Result<()> {
    let mut store = Store::open()?;
    store.device(&s.name)?;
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
    store.settings.save_state &= !s.no_snapshot;
    stop_on_interrupt(store.clone(), s.name.clone())?;
    follow_log(&store, &s.name);
    if !s.no_window {
        return window::run(store, &s.name, s.engine);
    }
    let running = engine::start(&store, &s.name, &s.engine)?;
    eprintln!("{} runs as {}. Press Ctrl+C to stop it", running.name, running.serial);
    wait_until_gone(&running);
    Ok(())
}

/// Puts `forma` on the PATH when the app starts, so the command is there without a further step.
/// shortcut: Linux only, the Windows installer has to do this there.
#[cfg(unix)]
pub fn install() -> Result<()> {
    // A second setup, for example a test, must not take over the command.
    if std::env::var_os("FORMA_CONFIG_DIR").is_some() {
        return Ok(());
    }
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let installed = std::env::split_paths(&paths).any(|d| d.join("forma").is_file());
    let base = directories::BaseDirs::new().context("No home folder found")?;
    match base.executable_dir().filter(|_| !installed) {
        Some(dir) => link(dir, &std::env::current_exe()?),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
pub fn install() -> Result<()> {
    Ok(())
}

/// Links `forma` in `dir` to the program. Replaces only a link that leads nowhere, never a file.
#[cfg(unix)]
fn link(dir: &std::path::Path, exe: &std::path::Path) -> Result<()> {
    let link = dir.join("forma");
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
        assert_eq!(read("").unwrap(), Command::Manager);
        assert_eq!(read("-list-avds").unwrap(), Command::List);
        assert_eq!(read("stop one").unwrap(), Command::Stop("one".into()));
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
        assert_eq!(std::fs::read_to_string(dir.join("forma")).unwrap(), "new");
        std::fs::remove_file(dir.join("forma")).unwrap();
        std::os::unix::fs::symlink(root.join("moved"), dir.join("forma")).unwrap();
        link(&dir, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("forma")).unwrap(), "new", "a dead link is replaced");
        std::fs::remove_file(dir.join("forma")).unwrap();
        std::fs::write(dir.join("forma"), "foreign").unwrap();
        link(&dir, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("forma")).unwrap(), "foreign");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_what_it_cannot_run() {
        for bad in ["start", "-avd", "stop", "-no-window", "-wipe-data -verbose", "@one -camera-back webcam0"] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
    }
}

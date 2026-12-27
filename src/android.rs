//! Google's Android CLI, an optional download for AI agents. Google does not allow others to pass it on, so it comes
//! straight from Google, after the user has accepted the licence. It lives in the folders of Forma and only Forma
//! updates it, so another copy on the computer stays as it is.

use crate::store::Store;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// Google's package with it. The checked part is a small launcher that gets the main program from Google.
pub const ID: &str = "cmdline-tools;latest";

/// What would work around Forma: these change its engine, images and devices, or the CLI itself.
const OURS: [(&str, &str); 3] = [
    ("sdk", "Forma manages the engine and the Android versions. Use the page Android versions"),
    ("emulator", "Forma manages the devices. Use `list`, `start` and `stop` of Forma"),
    ("update", "Forma updates the Android CLI. Use Update on the page Android versions, or `android-setup`"),
];

/// What an AI agent leaves to the user: signing in, and changes to the setup of the user's own programs.
const USERS: [&str; 3] = ["auth", "init", "completion"];

fn home(store: &Store) -> PathBuf {
    store.settings.images_dir.join("android-cli")
}

/// The version that Forma installed; `None` if the setup is not finished.
pub fn version(store: &Store) -> Option<String> {
    let version = fs::read_to_string(home(store).join("forma.version")).ok()?;
    store.installed_revision(ID).map(|_| version)
}

fn bare(store: &Store) -> Result<Command> {
    let name = if cfg!(windows) { "android.exe" } else { "android" };
    let exe = store.package_dir(ID)?.join("bin").join(name);
    if !exe.is_file() {
        bail!(
            "Google's Android CLI is not installed. Get it on the page Android versions, or with `{} android-setup`",
            crate::APP
        );
    }
    // Else the CLI would start adb itself, with a key that the devices do not know.
    if let Some(adb) = crate::engine::find_adb(&store.sdk_dir()) {
        let _ = crate::engine::quiet(Command::new(adb).arg("start-server")).output();
    }
    let mut command = Command::new(exe);
    command.args(["--no-metrics".into(), format!("--sdk={}", store.sdk_dir().display())]);
    command.env("ANDROID_USER_HOME", home(store)).env_remove("ANDROID_AVD_HOME").env_remove("ANDROID_CLI_DOWNLOAD_URL");
    crate::engine::quiet(&mut command);
    Ok(command)
}

/// The CLI with `args`, for a person or, more limited, for an AI agent.
pub fn command(store: &Store, args: &[String], agent: bool) -> Result<Command> {
    check(args, agent)?;
    let mut command = bare(store)?;
    command.args(args);
    Ok(command)
}

fn check(args: &[String], agent: bool) -> Result<()> {
    // An option before the command could hide it, or choose another SDK.
    let first = args.first().map_or("", String::as_str);
    if first.starts_with('-') && !["-h", "--help", "-V", "--version"].contains(&first) {
        bail!("Begin with the command, for example `docs search`");
    }
    if args.iter().any(|a| a == "--sdk" || a.starts_with("--sdk=")) {
        bail!("Forma sets --sdk itself");
    }
    if let Some((_, why)) = OURS.iter().find(|(c, _)| *c == first) {
        bail!("{why}");
    }
    let reads = ["list", "find", "--help", "-h"].contains(&args.get(1).map_or("", String::as_str));
    if agent && (USERS.contains(&first) || first == "skills" && !reads) {
        bail!("Only the user does this, in a terminal: {} android {}", crate::APP, args.join(" "));
    }
    Ok(())
}

fn run(mut command: Command) -> Result<String> {
    let Output { status, stdout, stderr } = command.stdin(Stdio::null()).output()?;
    let out = String::from_utf8_lossy(&stdout).trim().to_string();
    if !status.success() {
        let error = String::from_utf8_lossy(&stderr);
        bail!("{}", if error.trim().is_empty() { &out } else { error.trim() });
    }
    Ok(out)
}

/// Gets the main program from Google, or its newest version, and notes which one it is.
pub fn finish(store: &Store) -> Result<()> {
    fs::create_dir_all(home(store))?;
    let with = |arg: &str| {
        let mut command = bare(store)?;
        command.arg(arg);
        run(command).context("Google's Android CLI could not be set up")
    };
    with("--version")?;
    with("update")?;
    let version = with("--version")?;
    let version = version.lines().last().unwrap_or_default().trim();
    fs::write(home(store).join("forma.version"), version)?;
    Ok(())
}

/// Google's instructions for AI agents, which go into the folders of the agents on this computer.
#[derive(Clone, Copy)]
pub enum Skills {
    /// Only how to use the CLI.
    Basic,
    All,
    Update,
}

pub fn skills(store: &Store, what: Skills) -> Result<&'static str> {
    let args: &[&str] = match what {
        Skills::Basic => &["init"],
        Skills::All => &["skills", "add", "--all"],
        Skills::Update => &["skills", "update", "--all"],
    };
    let mut command = bare(store)?;
    command.args(args);
    run(command)?;
    Ok(match what {
        Skills::Basic | Skills::All => "Google's skills are now in the folders of your AI agents",
        Skills::Update => "Google's skills are up to date",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_works_around_forma() {
        let ok = |line: &str, agent| check(&line.split(' ').map(String::from).collect::<Vec<_>>(), agent).is_ok();
        for line in ["docs search adb", "layout --device=emulator-5554", "skills list", "--help", "analyze app.apk"] {
            assert!(ok(line, true) && ok(line, false), "{line}");
        }
        for line in [
            "emulator remove one",
            "sdk remove x",
            "update",
            "-v emulator remove one",
            "docs --sdk=/x",
            "layout --sdk /x",
        ] {
            assert!(!ok(line, true) && !ok(line, false), "{line}");
        }
        for line in ["auth login", "init", "skills add --all", "skills remove x", "skills"] {
            assert!(!ok(line, true) && ok(line, false), "{line}");
        }
    }
}

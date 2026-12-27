//! Newer versions of Forma itself, from its releases on GitHub.

use crate::download::Control;
use crate::store::Store;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The job of an update, beside those of the Android versions.
pub const ID: &str = "forma";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://api.github.com/repos/aiyu-ayaan/Forma/releases?per_page=30";

/// How this Forma was installed, which decides how it updates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    AppImage,
    Package,
    Installer,
}

impl Kind {
    /// `None` for a program that was built from source.
    pub fn find() -> Option<Self> {
        if cfg!(feature = "dev") {
            return None;
        }
        let exe = crate::cli::program().ok()?;
        if cfg!(windows) {
            return exe.with_file_name("uninstall.exe").is_file().then_some(Self::Installer);
        }
        if is_appimage(&exe) {
            return Some(Self::AppImage);
        }
        exe.starts_with("/usr/bin").then_some(Self::Package)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::AppImage => "AppImage",
            Self::Package => "Debian package",
            Self::Installer => "Windows installer",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::AppImage => ".AppImage",
            Self::Package => "_amd64.deb",
            Self::Installer => "-setup.exe",
        }
    }
}

fn is_appimage(file: &Path) -> bool {
    let mut head = [0; 11];
    fs::File::open(file).and_then(|mut f| f.read_exact(&mut head)).is_ok()
        && head.starts_with(b"\x7fELF")
        && head.ends_with(b"AI\x02")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: String,
    pub size: u64,
    file: String,
    url: String,
    sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub update: Option<Update>,
    /// What the update brings, or without one what this version brought.
    pub notes: String,
}

/// `1.2.3-beta.4` in the order of releases: alpha, beta, stable.
fn key(version: &str) -> Option<([u32; 3], u8, u32)> {
    let version = version.trim_start_matches('v');
    let (base, stage, number) = match version.split_once('-') {
        None => (version, 2, 0),
        Some((base, pre)) => {
            let (stage, number) = pre.split_once('.')?;
            let stage = ["alpha", "beta"].iter().position(|s| *s == stage)?;
            (base, stage as u8, number.parse().ok()?)
        }
    };
    let parts: Vec<u32> = base.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    Some((parts.try_into().ok()?, stage, number))
}

/// The newest release for this system. An alpha also gets later alphas, a stable version only stable ones.
fn pick(releases: &Value, installed: &str, suffix: &str) -> Found {
    let releases = releases.as_array().map_or(&[][..], |r| r);
    let tag = |r: &Value| r["tag_name"].as_str().unwrap_or_default().trim_start_matches('v').to_string();
    let notes = |r: &Value| r["body"].as_str().unwrap_or_default().trim().replace('\r', "");
    let now = key(installed);
    let best = releases
        .iter()
        .filter_map(|r| {
            let new = key(&tag(r)).filter(|k| now.is_some_and(|n| *k > n && k.1 >= n.1))?;
            let asset =
                r["assets"].as_array()?.iter().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with(suffix)))?;
            let update = Update {
                version: tag(r),
                size: asset["size"].as_u64()?,
                file: Path::new(asset["name"].as_str()?).file_name()?.to_str()?.into(),
                url: asset["browser_download_url"].as_str()?.into(),
                sha256: asset["digest"].as_str()?.strip_prefix("sha256:")?.into(),
            };
            Some((new, update, notes(r)))
        })
        .max_by_key(|(k, ..)| *k);
    match best {
        Some((_, update, notes)) => Found { update: Some(update), notes },
        None => {
            let own = releases.iter().find(|r| tag(r) == installed);
            Found { update: None, notes: own.map(notes).unwrap_or_default() }
        }
    }
}

/// Asks GitHub. It learns nothing but the address of this computer.
pub fn check() -> Result<Found> {
    let Some(kind) = Kind::find() else {
        bail!("This Forma was built from source. Get the new source and build it again");
    };
    // For tests, and for a mirror.
    let url = std::env::var("FORMA_RELEASES_URL").unwrap_or(RELEASES.into());
    let mut response = crate::download::agent().get(&url).call().context("GitHub did not answer. Try again later")?;
    let releases = serde_json::from_str(&response.body_mut().read_to_string()?)?;
    Ok(pick(&releases, VERSION, kind.suffix()))
}

/// Downloads, checks and installs it. Forma then has to end, and `restart` starts the new one.
pub fn install(store: &Store, update: &Update, control: &Control) -> Result<()> {
    let kind = Kind::find().context("This Forma was built from source")?;
    if kind == Kind::Installer && !crate::engine::running(&store.devices()).is_empty() {
        bail!("Stop your devices first. Windows cannot replace a program that runs");
    }
    let exe = crate::cli::program()?;
    let downloads = directories::UserDirs::new().and_then(|d| Some(d.download_dir()?.to_path_buf()));
    let folder = match kind {
        // In its own folder, so that the change at the end is one step.
        Kind::AppImage => exe.parent().context("no folder")?.to_path_buf(),
        _ => downloads.filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir),
    };
    let part: PathBuf = folder.join(format!("{}.part", update.file));
    crate::download::get(&update.url, update.size, &update.sha256, &part, control)
        .with_context(|| format!("Forma stays at {VERSION}"))?;
    if kind == Kind::AppImage {
        if !is_appimage(&part) {
            fs::remove_file(&part)?;
            bail!("The download is no AppImage. Forma stays at {VERSION}");
        }
        fs::set_permissions(&part, fs::metadata(&exe)?.permissions())?;
        // Devices that run keep the old file open until they stop.
        return fs::rename(&part, &exe).with_context(|| format!("Cannot replace {}", exe.display()));
    }
    let file = folder.join(&update.file);
    fs::rename(&part, &file)?;
    if kind == Kind::Installer {
        Command::new(&file).spawn().with_context(|| format!("Cannot start {}", file.display()))?;
        return Ok(());
    }
    // The system asks for the password in its own window.
    let done = Command::new("pkexec").args(["apt-get", "install", "-y"]).arg(&file).output();
    if !done.is_ok_and(|o| o.status.success()) {
        bail!("Not installed. Run: sudo apt install \"{}\"", file.display());
    }
    let _ = fs::remove_file(&file);
    Ok(())
}

/// Opens the new Forma. On Windows its installer offers that.
pub fn restart() -> Result<()> {
    if cfg!(not(windows)) {
        crate::engine::detach(Command::new(crate::cli::program()?).arg("app")).spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn picks_the_newest_release_with_a_file_for_this_system() {
        let release = |tag: &str, files: &[&str]| {
            let assets: Vec<_> = files
                .iter()
                .map(|f| json!({"name": f, "size": 5, "digest": "sha256:ab", "browser_download_url": format!("u/{f}")}))
                .collect();
            json!({"tag_name": format!("v{tag}"), "body": tag, "assets": assets})
        };
        let list = json!([
            release("1.2.0-alpha.1", &["a.AppImage"]),
            release("1.1.0", &["b.AppImage", "b_amd64.deb"]),
            release("1.10.0", &["c-setup.exe"]),
            release("1.1.0-beta.2", &["d.AppImage"]),
        ]);
        let find = |installed, suffix| {
            let found = pick(&list, installed, suffix);
            (found.update.map(|u| u.version), found.notes)
        };
        let some = |v: &str| (Some(v.to_string()), v.to_string());
        assert_eq!(find("1.0.0", ".AppImage"), some("1.1.0"), "a stable version gets no alpha");
        assert_eq!(find("1.1.0-alpha.3", ".AppImage"), some("1.2.0-alpha.1"));
        assert_eq!(find("1.1.0-beta.2", ".AppImage"), some("1.1.0"), "the stable one is newer than its beta");
        assert_eq!(find("1.9.0", "-setup.exe"), some("1.10.0"), "by number, not by letter");
        assert_eq!(find("1.1.0", ".AppImage"), (None, "1.1.0".into()));
        assert_eq!(pick(&json!({"message": "limit"}), "1.0.0", ".AppImage").update, None);
        assert_eq!(key("1.0"), None);
        assert_eq!(key("1.0.0-rc.1"), None);
    }
}

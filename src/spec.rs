//! Devices as code: `forma.toml` says what a device has, and Forma makes the device match. Each part is applied only
//! when it changed, so a second run does nothing.

use crate::download::{hash_file, human};
use crate::engine::{self, Port, Running, adb};
use crate::store::{Device, Store, UP_STATE, valid_name, write_atomic};
use crate::window;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const FILE: &str = "forma.toml";

/// The snapshot of the finished device. Copies begin there.
pub const READY: &str = "forma-up";

/// Both the first file of a project and the description of the format, for people and for AI agents.
pub const TEMPLATE: &str = r#"# A device as code. `forma plan` shows what would change, `forma up` does it.
# Paths are relative to this file. Everything except name and android may be left out.

[device]
name = "my-app"             # Forma creates this device; it never takes over one that you made yourself
android = "37.2"            # API level, or a full image id from `list_images`
play_store = true           # false: Google APIs without the Play Store
layout = "phone"            # phone, foldable, tablet or desktop
reverse_ports = []          # [8080]: the device reaches port 8080 of this computer as localhost:8080

# Apps that are installed. Repeat the block for more of them.
# [[app]]
# apk = "app/build/outputs/apk/debug/app-debug.apk"
# package = "com.example.app"
# permissions = ["CAMERA", "android.permission.POST_NOTIFICATIONS"]
# locale = "de-DE"          # language of this app, from Android 13

# Files that are copied to the device.
# [[file]]
# from = "testdata/photo.jpg"
# to = "/sdcard/Download/photo.jpg"

# Settings of Android, as in `adb shell settings put global NAME VALUE`. Also settings.system and settings.secure.
# [settings.global]
# window_animation_scale = 0
# transition_animation_scale = 0
# animator_duration_scale = 0
"#;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    device: RawDevice,
    #[serde(default)]
    app: Vec<App>,
    #[serde(default)]
    file: Vec<Push>,
    #[serde(default)]
    settings: BTreeMap<Space, BTreeMap<String, toml::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDevice {
    name: String,
    android: String,
    #[serde(default = "yes")]
    play_store: bool,
    #[serde(default = "phone")]
    layout: String,
    #[serde(default)]
    reverse_ports: Vec<u16>,
}

fn yes() -> bool {
    true
}

fn phone() -> String {
    "phone".into()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct App {
    apk: PathBuf,
    package: String,
    #[serde(default)]
    permissions: Vec<String>,
    locale: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Push {
    from: PathBuf,
    to: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum Space {
    Global,
    System,
    Secure,
}

/// One thing on the device.
#[derive(Clone, Debug)]
enum Part {
    App(App),
    File(Push),
    Setting(String),
}

/// What the file asks for, checked.
#[derive(Debug)]
pub struct Spec {
    pub name: String,
    pub image: String,
    layout: usize,
    ports: Vec<u16>,
    /// By key, for example `app com.example`, with a fingerprint of the content.
    parts: BTreeMap<String, (String, Part)>,
}

/// Key to fingerprint of everything that Forma put on the device.
type State = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Add(String),
    Update(String),
    Remove(String),
}

impl std::fmt::Display for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Add(key) => write!(f, "+ {key}"),
            Self::Update(key) => write!(f, "~ {key}"),
            Self::Remove(key) => write!(f, "- {key}"),
        }
    }
}

/// Only characters that no shell reads as something else.
fn plain(what: &str, word: &str) -> Result<()> {
    if word.is_empty() || word.starts_with('-') || !word.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        bail!("{word:?} is not a valid {what}");
    }
    Ok(())
}

/// For the shell of the device.
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

impl Spec {
    /// `path` may also be the folder of the file.
    pub fn open(path: &Path) -> Result<Self> {
        let path = if path.is_dir() { path.join(FILE) } else { path.to_path_buf() };
        let text = fs::read_to_string(&path)
            .with_context(|| format!("Cannot read {}. `{} init` writes a first one", path.display(), crate::APP))?;
        let folder = std::path::absolute(&path)?.parent().context("The file has no folder")?.to_path_buf();
        Self::read(&text, &folder).with_context(|| path.display().to_string())
    }

    /// Paths in `text` start at `folder`.
    pub fn read(text: &str, folder: &Path) -> Result<Self> {
        let raw: Raw = toml::from_str(text)?;
        let RawDevice { name, android, play_store, layout, reverse_ports } = raw.device;
        if !valid_name(&name) {
            bail!("Use up to 40 letters, digits, dots, dashes or underscores for the name");
        }
        let image = if android.contains(';') {
            android
        } else {
            plain("Android version", &android)?;
            let tag = if play_store { "google_apis_playstore" } else { "google_apis" };
            let abi = if cfg!(target_arch = "aarch64") { "arm64-v8a" } else { "x86_64" };
            format!("system-images;android-{android};{tag};{abi}")
        };
        let mut parts = BTreeMap::new();
        let mut add = |key: String, print: String, part: Part| match parts.insert(key.clone(), (print, part)) {
            Some(_) => bail!("{key} is there twice"),
            None => Ok(()),
        };
        for mut app in raw.app {
            plain("package", &app.package)?;
            for p in &mut app.permissions {
                if !p.contains('.') {
                    *p = format!("android.permission.{p}");
                }
                plain("permission", p)?;
            }
            app.permissions.sort();
            app.locale.iter().try_for_each(|l| plain("locale", l))?;
            app.apk = folder.join(&app.apk);
            let print = format!(
                "{} {} {}",
                hash_file(&app.apk)?,
                app.locale.as_deref().unwrap_or("-"),
                app.permissions.join(",")
            );
            add(format!("app {}", app.package), print, Part::App(app))?;
        }
        for mut file in raw.file {
            if !file.to.starts_with('/') || file.to.ends_with('/') || file.to.contains(['\n', '\r']) {
                bail!("`to` needs the full name of the file on the device: {:?}", file.to);
            }
            file.from = folder.join(&file.from);
            if !file.from.is_file() {
                bail!("{} is not a file", file.from.display());
            }
            add(format!("file {}", file.to), hash_file(&file.from)?, Part::File(file))?;
        }
        for (space, values) in raw.settings {
            let space = format!("{space:?}").to_lowercase();
            for (key, value) in values {
                plain("setting", &key)?;
                let value = match value {
                    toml::Value::String(s) if !s.is_empty() && !s.contains(['\n', '\r']) => s,
                    toml::Value::Integer(n) => n.to_string(),
                    toml::Value::Float(n) => n.to_string(),
                    toml::Value::Boolean(b) => i32::from(b).to_string(),
                    _ => bail!("The setting {key} needs a text or a number"),
                };
                add(format!("setting {space} {key}"), value.clone(), Part::Setting(value))?;
            }
        }
        Ok(Self { name, image, layout: engine::layout_number(&layout)?, ports: reverse_ports, parts })
    }

    fn changes(&self, state: &State) -> Vec<Change> {
        let mut all: Vec<Change> =
            state.keys().filter(|k| !self.parts.contains_key(*k)).cloned().map(Change::Remove).collect();
        all.extend(self.parts.iter().filter_map(|(key, (print, _))| match state.get(key) {
            None => Some(Change::Add(key.clone())),
            Some(old) if old != print => Some(Change::Update(key.clone())),
            Some(_) => None,
        }));
        all
    }

    /// The device of this file, if it exists. An error if somebody else made it or it has another Android.
    fn device(&self, store: &Store) -> Result<Option<Device>> {
        let Ok(device) = store.device(&self.name) else { return Ok(None) };
        if !device.dir.join(UP_STATE).is_file() {
            bail!(
                "A device named {} exists already, and `{} up` did not create it. Choose another name",
                self.name,
                crate::APP
            );
        }
        if device.image != self.image {
            bail!(
                "{} runs {}, but the file asks for {}. Delete the device in Forma or choose another name",
                self.name,
                device.image,
                self.image
            );
        }
        Ok(Some(device))
    }

    /// What `up` would do, in the order it does it.
    pub fn plan(&self, store: &Store) -> Result<Vec<Change>> {
        let mut all = Vec::new();
        let state = match self.device(store)? {
            Some(device) => {
                let state = load(&device)?;
                match engine::find(store, &self.name) {
                    Ok(r) => real(&r, state)?,
                    Err(_) => state,
                }
            }
            None => {
                if store.installed_revision(&self.image).is_none() {
                    all.push(Change::Add(format!("image {}", self.image)));
                }
                all.push(Change::Add(format!("device {}", self.name)));
                State::new()
            }
        };
        all.extend(self.changes(&state));
        Ok(all)
    }

    /// Creates the device if needed, starts it and applies every change. The image must be installed.
    /// `tell` hears each step.
    fn up(&self, store: &Store, headless: bool, tell: &dyn Fn(&str)) -> Result<Running> {
        let _one = self.lock(store)?;
        let device = self.ready_device(store, tell)?;
        let r = engine::start(store, &self.name, headless, &[])?;
        self.apply(&device, &r, tell)?;
        self.finish(&r)?;
        Ok(r)
    }

    /// Prepares the device if anything changed, and then starts `count` throwaway copies of it.
    fn copies(&self, store: &Store, count: usize, headless: bool, tell: &dyn Fn(&str)) -> Result<Vec<Running>> {
        let _one = self.lock(store)?;
        // Before the device is prepared, which takes a while.
        engine::allow_copies(store, count)?;
        let device = self.ready_device(store, tell)?;
        if engine::find(store, &self.name).is_ok() {
            bail!(
                "{0} itself is running. Stop it first (`{1} stop {0}`), then start copies of it",
                self.name,
                crate::APP
            );
        }
        if !self.changes(&load(&device)?).is_empty() || !engine::snapshots(&device.dir).iter().any(|s| s == READY) {
            let r = engine::start(store, &self.name, true, &[])?;
            let result = self.apply(&device, &r, tell);
            engine::stop(&r)?;
            result?;
        }
        let options = ["-snapshot".to_string(), READY.into()];
        let mut started = Vec::new();
        for _ in 0..count {
            let one = engine::new_copy(store, &self.name).and_then(|(name, _port)| {
                let r = engine::start(store, &name, headless, &options)?;
                started.push(r.clone());
                engine::wait_for_boot(&r)?;
                self.finish(&r)
            });
            if let Err(e) = one {
                // All or nothing: nobody would know about the others.
                started.iter().for_each(|r| drop(engine::stop(r)));
                return Err(e);
            }
        }
        Ok(started)
    }

    /// The device, or with `copies` that many copies of it, with windows unless `headless`.
    pub fn run(
        &self,
        store: &Store,
        copies: Option<usize>,
        headless: bool,
        tell: &dyn Fn(&str),
    ) -> Result<Vec<Running>> {
        let started = match copies {
            Some(count) => self.copies(store, count, headless, tell)?,
            None => vec![self.up(store, headless, tell)?],
        };
        for r in started.iter().filter(|r| !headless && !window::is_open(store, &r.name)) {
            window::show(r)?;
        }
        Ok(started)
    }

    /// Stops the device of the file and all copies of it. Returns their names.
    pub fn down(&self, store: &Store) -> Result<Vec<String>> {
        self.device(store)?;
        let mut stopped = Vec::new();
        for r in engine::running(&store.devices()).iter().filter(|r| engine::split_copy(&r.name).0 == self.name) {
            engine::stop(r)?;
            stopped.push(r.name.clone());
        }
        Ok(stopped)
    }

    fn lock(&self, store: &Store) -> Result<File> {
        fs::create_dir_all(store.avd_home())?;
        let lock = File::create(store.avd_home().join(format!("{}.up", self.name)))?;
        lock.lock().context("Cannot lock the device")?;
        Ok(lock)
    }

    fn ready_device(&self, store: &Store, tell: &dyn Fn(&str)) -> Result<Device> {
        if let Some(device) = self.device(store)? {
            return Ok(device);
        }
        let device = store.create_device(&self.name, &self.image)?;
        save(&device, &State::new())?;
        tell(&format!("+ device {}", self.name));
        Ok(device)
    }

    fn apply(&self, device: &Device, r: &Running, tell: &dyn Fn(&str)) -> Result<()> {
        engine::wait_for_boot(r)?;
        // Somebody may have removed something by hand.
        let mut state = real(r, load(device)?)?;
        let changes = self.changes(&state);
        for change in &changes {
            tell(&change.to_string());
            match change {
                Change::Remove(key) => {
                    remove(r, key).with_context(|| key.clone())?;
                    state.remove(key);
                }
                Change::Add(key) | Change::Update(key) => {
                    let (print, part) = &self.parts[key];
                    let old = state.remove(key);
                    put(r, key, part, old.as_deref()).with_context(|| key.clone())?;
                    state.insert(key.clone(), print.clone());
                }
            }
            // After each step, so that a failure later does not repeat this one.
            save(device, &state)?;
        }
        if !changes.is_empty() || !r.snapshots().iter().any(|s| s == READY) {
            // The engine always starts as a phone, so the snapshot must not hold another layout.
            engine::set_layout(r, 0)?;
            adb(r, &["shell", "sync"])?;
            engine::emu(r, &["avd", "snapshot", "save", READY])?;
        }
        Ok(())
    }

    /// What the engine forgets at each stop.
    fn finish(&self, r: &Running) -> Result<()> {
        // adb can lose the device once more, some seconds after a snapshot was loaded.
        for _ in 0..3 {
            if self.try_finish(r).is_ok() {
                return Ok(());
            }
            engine::wait_for_adb(r)?;
        }
        self.try_finish(r)
    }

    fn try_finish(&self, r: &Running) -> Result<()> {
        engine::set_layout(r, self.layout)?;
        let open = if self.ports.is_empty() { Vec::new() } else { Port::all(r)? };
        for port in self.ports.iter().map(|&p| Port { back: true, computer: p, device: p }) {
            if !open.contains(&port) {
                port.open(r)?;
            }
        }
        Ok(())
    }
}

fn load(device: &Device) -> Result<State> {
    let file = device.dir.join(UP_STATE);
    serde_json::from_str(&fs::read_to_string(&file)?).with_context(|| format!("{} is damaged", file.display()))
}

fn save(device: &Device, state: &State) -> Result<()> {
    write_atomic(&device.dir.join(UP_STATE), &serde_json::to_string_pretty(state)?)
}

fn shell(r: &Running, command: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&adb(r, &["shell", command])?).trim().to_string())
}

/// The state without the parts that are no longer on the device.
fn real(r: &Running, mut state: State) -> Result<State> {
    engine::wait_for_boot(r)?;
    let mut gone = Vec::new();
    for (key, print) in &state {
        let there = match &key.splitn(3, ' ').collect::<Vec<_>>()[..] {
            ["app", package] => shell(r, &format!("pm path {package} || true"))?.starts_with("package:"),
            ["setting", space, name] => shell(r, &format!("settings get {space} {name}"))? == *print,
            _ => match key.strip_prefix("file ") {
                Some(file) => shell(r, &format!("test -f {} && echo yes || true", quoted(file)))? == "yes",
                None => true,
            },
        };
        if !there {
            gone.push(key.clone());
        }
    }
    gone.iter().for_each(|key| drop(state.remove(key)));
    Ok(state)
}

fn put(r: &Running, key: &str, part: &Part, old: Option<&str>) -> Result<()> {
    match part {
        Part::App(app) => {
            engine::install(r, &app.apk)?;
            let package = &app.package;
            if !shell(r, &format!("pm path {package} || true"))?.starts_with("package:") {
                bail!("{} was installed, but its package is not {package}. Correct `package`", app.apk.display());
            }
            let before = old.and_then(|o| o.split(' ').nth(2)).unwrap_or_default();
            for p in before.split(',').filter(|p| !p.is_empty() && !app.permissions.iter().any(|q| q == p)) {
                // The new version of the app may not ask for it any more.
                let _ = shell(r, &format!("pm revoke {package} {p}"));
            }
            for p in &app.permissions {
                shell(r, &format!("pm grant {package} {p}"))?;
            }
            let locale = app.locale.as_deref().unwrap_or_default();
            if !locale.is_empty() || old.is_some_and(|o| o.split(' ').nth(1) != Some("-")) {
                shell(r, &format!("cmd locale set-app-locales {package} --user 0 --locales {}", quoted(locale)))?;
            }
            if !locale.is_empty()
                && !shell(r, &format!("cmd locale get-app-locales {package} --user 0"))?.contains(locale)
            {
                bail!("Android did not take the locale {locale}. It needs Android 13 or later");
            }
        }
        Part::File(file) => {
            let from = file.from.to_str().context("The file name is not readable")?;
            adb(r, &["push", from, &file.to])?;
        }
        Part::Setting(value) => {
            let place = key.strip_prefix("setting ").unwrap_or(key);
            shell(r, &format!("settings put {place} {}", quoted(value)))?;
            let now = shell(r, &format!("settings get {place}"))?;
            if now != *value {
                bail!("Android keeps {now} instead of {value}");
            }
        }
    }
    Ok(())
}

fn remove(r: &Running, key: &str) -> Result<()> {
    match key.split_once(' ') {
        Some(("app", package)) => adb(r, &["uninstall", package]).map(drop),
        Some(("file", file)) => shell(r, &format!("rm -f {}", quoted(file))).map(drop),
        Some(("setting", place)) => shell(r, &format!("settings delete {place}")).map(drop),
        _ => bail!("Forma does not know this part"),
    }
}

/// Installs the image of the file, and the engine if it is missing. Needs the network.
pub fn download(store: &mut Store, image: &str, accept: bool, tell: &dyn Fn(&str)) -> Result<()> {
    use crate::{catalog::Catalog, download::Jobs};
    if store.installed_revision(image).is_some() {
        return Ok(());
    }
    let catalog = Catalog::fetch()?;
    catalog.find(image).with_context(|| format!("Google has no image {image} for this computer"))?;
    for package in crate::download::needed(store, &catalog, image)? {
        let text = catalog.licences.get(&package.licence).context("Google's list has no licence text")?;
        if store.accepted(&package.licence, text) {
            continue;
        }
        if !accept {
            bail!(
                "Google's licence {} is not accepted yet. Read it at https://developer.android.com/studio/terms and \
                 accept it in the Forma window, or run `{} up --accept-licence`",
                package.licence,
                crate::APP
            );
        }
        store.accept(&package.licence, text)?;
    }
    let jobs = Jobs::default();
    jobs.start(store, &catalog, image)?;
    let job = jobs.get(image).context("The download did not start")?;
    let mut told = None;
    loop {
        if let Some(result) = &*job.result.lock().unwrap() {
            return result.clone().map_err(anyhow::Error::msg);
        }
        let p = job.control.snapshot();
        let tenth = p.done * 10 / p.total.max(1);
        let now = (job.current.lock().unwrap().clone(), p.phase, tenth);
        if p.total > 0 && told.as_ref() != Some(&now) {
            tell(&format!("  {}: {:?} {} of {}", now.0, p.phase, human(p.done), human(p.total)));
            told = Some(now);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("forma-spec-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.apk"), "one").unwrap();
        dir
    }

    const HEAD: &str = "[device]\nname = \"one\"\nandroid = \"37.2\"\n";

    #[test]
    fn the_template_and_its_examples_are_valid() {
        let dir = folder("template");
        let spec = Spec::read(TEMPLATE, &dir).unwrap();
        assert_eq!((spec.name.as_str(), spec.parts.len()), ("my-app", 0));
        assert!(spec.image.starts_with("system-images;android-37.2;google_apis_playstore;"));
        let comment = |l: &str| l.starts_with("# [") || l.starts_with("# ") && l.contains(" = ") && !l.contains('`');
        let all: String = TEMPLATE.lines().map(|l| if comment(l) { &l[2..] } else { l }).collect::<Vec<_>>().join("\n");
        for file in ["app/build/outputs/apk/debug/app-debug.apk", "testdata/photo.jpg"] {
            fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
            fs::write(dir.join(file), "x").unwrap();
        }
        assert_eq!(Spec::read(&all, &dir).unwrap().parts.len(), 5);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plans_only_what_changed() {
        let dir = folder("plan");
        let read = |more: &str| Spec::read(&format!("{HEAD}{more}"), &dir).unwrap();
        let app = "[[app]]\napk = \"a.apk\"\npackage = \"com.a\"\n";
        let spec = read(&format!("{app}[settings.global]\nx = 0\n"));
        let state: State = spec.parts.iter().map(|(k, (print, _))| (k.clone(), print.clone())).collect();
        assert_eq!(spec.changes(&State::new()).len(), 2);
        assert_eq!(spec.changes(&state), []);
        let more = read(&format!("{app}permissions = [\"CAMERA\"]\n"));
        let expected = [Change::Remove("setting global x".into()), Change::Update("app com.a".into())];
        assert_eq!(more.changes(&state), expected);
        fs::write(dir.join("a.apk"), "two").unwrap();
        assert_eq!(read(app).changes(&state)[1], Change::Update("app com.a".into()), "a new build of the app");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_what_could_reach_a_shell_or_is_misspelt() {
        let dir = folder("bad");
        for bad in [
            "[[app]]\napk = \"a.apk\"\npackage = \"a;reboot\"",
            "[[app]]\napk = \"a.apk\"\npackage = \"a\"\npermissions = [\"$(id)\"]",
            "[[app]]\napk = \"a.apk\"\npackage = \"a\"\nlocale = \"de DE\"",
            "[[app]]\napk = \"none.apk\"\npackage = \"a\"",
            "[[app]]\napk = \"a.apk\"\npackage = \"a\"\n[[app]]\napk = \"a.apk\"\npackage = \"a\"",
            "[[file]]\nfrom = \"a.apk\"\nto = \"Download/a\"",
            "[settings.global]\n\"a b\" = 1",
            "[settings.other]\na = 1",
            "colour = \"red\"",
            "layout = \"round\"",
        ] {
            assert!(Spec::read(&format!("{HEAD}{bad}"), &dir).is_err(), "{bad}");
        }
        assert_eq!(quoted("a'b"), r"'a'\''b'");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn never_takes_over_a_device_of_the_user() {
        let (store, root) = crate::store::tests::store("spec");
        let spec = Spec::read(HEAD, &root).unwrap();
        assert_eq!(spec.plan(&store).unwrap().len(), 2, "the image and the device");
        let dir = root.join("devices/one.avd");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(store.avd_home()).unwrap();
        let ini = |image: &str| format!("path={}\nforma.image={image}\n", dir.display());
        fs::write(store.avd_home().join("one.ini"), ini(&spec.image)).unwrap();
        assert!(spec.plan(&store).unwrap_err().to_string().contains("did not create it"));
        fs::write(dir.join(UP_STATE), "{}").unwrap();
        assert_eq!(spec.plan(&store).unwrap(), []);
        fs::write(store.avd_home().join("one.ini"), ini("system-images;android-30;google_apis;x86_64")).unwrap();
        assert!(spec.plan(&store).is_err(), "another Android");
        fs::remove_dir_all(root).unwrap();
    }
}

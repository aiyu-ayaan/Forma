//! Settings, folders and virtual devices on disk.

use crate::download::human;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Written into a package folder once it is complete; holds the revision.
pub const MARKER: &str = "forma.revision";

/// In the folder of a device that `forma up` made: what it put there.
pub const UP_STATE: &str = "forma-up.json";

/// When the sound of a device plays on this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sound {
    #[default]
    Window,
    Always,
    Never,
}

impl Sound {
    pub fn plays(self, headless: bool) -> bool {
        self == Self::Always || self == Self::Window && !headless
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Engine and system images.
    pub images_dir: PathBuf,
    /// Default folder for the user data of new devices.
    pub devices_dir: PathBuf,
    /// Licence id to the SHA-1 of the text that was accepted.
    pub accepted: BTreeMap<String, String>,
    /// Keep what runs on a device when it stops, so the next start continues there.
    pub save_state: bool,
    pub sound: Sound,
    /// Throwaway copies are off until the user turns them on, because each takes several GB of memory.
    pub copies: bool,
    /// How many of them may run at once, of all devices together.
    pub max_copies: usize,
    /// Minutes until a device that nobody uses goes to sleep; 0 means never.
    pub sleep_after: u32,
    /// Ask GitHub for a newer Forma when its window opens.
    pub check_updates: bool,
    /// The version for which the user chose Later.
    pub skipped_update: Option<String>,
    /// The device that `forma` starts when no name is given.
    pub default_device: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        let data = dirs().map_or_else(|| PathBuf::from("forma"), |d| d.data_local_dir().to_path_buf());
        Self {
            images_dir: data.join("images"),
            devices_dir: data.join("devices"),
            accepted: BTreeMap::new(),
            save_state: true,
            sound: Sound::default(),
            copies: false,
            max_copies: 2,
            sleep_after: 0,
            check_updates: true,
            skipped_update: None,
            default_device: None,
        }
    }
}

/// Each flavour has these for itself. All other settings, above all the folders, belong to both.
const OWN: [&str; 3] = ["save_state", "sound", "default_device"];
const SHARED_FILE: &str = "settings.json";

type Values = serde_json::Map<String, serde_json::Value>;

/// Nothing when there is no such file yet.
fn read_values(file: &Path) -> Result<Option<Values>> {
    match fs::read_to_string(file) {
        Ok(t) => Ok(Some(serde_json::from_str(&t).with_context(|| format!("{} is damaged", file.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Cannot read {}", file.display())),
    }
}

/// The dev flavour uses the same folders, so both have the same images, devices and saved states.
fn dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "forma")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    pub image: String,
    pub dir: PathBuf,
}

#[derive(Clone)]
pub struct Store {
    config_dir: PathBuf,
    /// The file of the dev flavour for its own settings. The prod flavour keeps everything in the shared file.
    own_file: Option<&'static str>,
    pub settings: Settings,
    /// The settings as they were last read or written here.
    saved: Values,
}

impl Store {
    pub fn open() -> Result<Self> {
        // FORMA_CONFIG_DIR keeps a second, separate setup, for example for tests.
        if let Some(dir) = std::env::var_os("FORMA_CONFIG_DIR") {
            return Self::open_at(dir.into());
        }
        let store = Self::open_at(dirs().context("No home folder found")?.config_dir().to_path_buf())?;
        // Devices that are in the folder already, for example after a new installation of the system.
        if store.settings.devices_dir.is_dir() {
            store.scan(&store.settings.devices_dir)?;
        }
        Ok(store)
    }

    fn open_at(config_dir: PathBuf) -> Result<Self> {
        Self::open_as(config_dir, cfg!(feature = "dev").then_some("settings-dev.json"))
    }

    fn open_as(config_dir: PathBuf, own_file: Option<&'static str>) -> Result<Self> {
        let mut values = read_values(&config_dir.join(SHARED_FILE))?.unwrap_or_default();
        let own = own_file.map(|f| read_values(&config_dir.join(f))).transpose()?.flatten();
        // The dev flavour starts with the settings of the other one.
        let first = own_file.is_some() && own.is_none() && !values.is_empty();
        if let Some(own) = own {
            values.retain(|key, _| !OWN.contains(&key.as_str()));
            values.extend(own.into_iter().filter(|(key, _)| OWN.contains(&key.as_str())));
        }
        let settings: Settings = serde_json::from_value(values.into())
            .with_context(|| format!("The settings in {} are damaged", config_dir.display()))?;
        let mut store = Self { config_dir, own_file, saved: Values::new(), settings };
        store.saved = store.values()?;
        if first {
            store.save()?;
        }
        Ok(store)
    }

    fn values(&self) -> Result<Values> {
        match serde_json::to_value(&self.settings)? {
            serde_json::Value::Object(values) => Ok(values),
            _ => bail!("The settings are damaged"),
        }
    }

    /// Writes only what changed here, because another window or flavour may have changed something else.
    pub fn save(&mut self) -> Result<()> {
        fs::create_dir_all(self.avd_home())?;
        let now = self.values()?;
        for file in [Some(SHARED_FILE), self.own_file].into_iter().flatten() {
            let own = file != SHARED_FILE;
            let here = |key: &str| self.own_file.is_none() || OWN.contains(&key) == own;
            let path = self.config_dir.join(file);
            let old = read_values(&path)?;
            let mut new = old.clone().unwrap_or_default();
            for (key, value) in now.iter().filter(|(key, _)| here(key)) {
                if old.is_none() || self.saved.get(key) != Some(value) {
                    new.insert(key.clone(), value.clone());
                }
            }
            if old.as_ref() != Some(&new) {
                write_atomic(&path, &serde_json::to_string_pretty(&new)?)?;
            }
        }
        self.saved = now;
        Ok(())
    }

    /// Holds the place of the one window with devices and settings. If another process has it, asks that window to
    /// come to the front and returns nothing.
    pub fn only_window(&self) -> Result<Option<fs::File>> {
        fs::create_dir_all(&self.config_dir)?;
        let lock = fs::File::create(self.config_dir.join(format!("{}.lock", crate::APP)))?;
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {
                fs::write(self.wanted_file(), "")?;
                Ok(None)
            }
            other => {
                other.context("Cannot lock the Forma window")?;
                // A request that nobody heard.
                self.window_wanted();
                Ok(Some(lock))
            }
        }
    }

    fn wanted_file(&self) -> PathBuf {
        self.config_dir.join(format!("{}.show", crate::APP))
    }

    /// True once after each such request.
    pub fn window_wanted(&self) -> bool {
        fs::remove_file(self.wanted_file()).is_ok()
    }

    pub fn accepted(&self, licence: &str, text: &str) -> bool {
        self.settings.accepted.get(licence) == Some(&hash(text))
    }

    pub fn accept(&mut self, licence: &str, text: &str) -> Result<()> {
        self.settings.accepted.insert(licence.into(), hash(text));
        self.save()
    }

    pub fn downloads_dir(&self) -> PathBuf {
        self.settings.images_dir.join("downloads")
    }

    /// Google's engine expects this folder layout.
    pub fn sdk_dir(&self) -> PathBuf {
        self.settings.images_dir.join("sdk")
    }

    pub fn package_dir(&self, id: &str) -> Result<PathBuf> {
        let path: PathBuf = id.split(';').collect();
        if id.is_empty() || path.components().any(|c| !matches!(c, Component::Normal(_))) {
            bail!("Not a valid package id: {id}");
        }
        Ok(self.sdk_dir().join(path))
    }

    pub fn installed_revision(&self, id: &str) -> Option<String> {
        let dir = self.package_dir(id).ok()?;
        // Android Studio's packages have only Google's own file.
        fs::read_to_string(dir.join(MARKER))
            .ok()
            .or_else(|| read_ini(&dir.join("source.properties")).remove("Pkg.Revision"))
    }

    pub fn avd_home(&self) -> PathBuf {
        self.config_dir.join("avd")
    }

    /// Where the engine writes while a device runs.
    pub fn log_file(&self, name: &str) -> PathBuf {
        self.avd_home().join(format!("{name}.log"))
    }

    pub fn devices(&self) -> Vec<Device> {
        let mut found: Vec<Device> = fs::read_dir(self.avd_home())
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let path = e.ok()?.path();
                if path.extension()? != "ini" {
                    return None;
                }
                let ini = read_ini(&path);
                Some(Device {
                    name: path.file_stem()?.to_str()?.into(),
                    image: ini.get("forma.image")?.clone(),
                    dir: ini.get("path")?.into(),
                })
            })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        found
    }

    /// The chosen device, or the first one while none is chosen or the chosen one is gone.
    pub fn default_device(&self) -> Option<Device> {
        let mut devices = self.devices();
        let chosen = devices.iter().position(|d| Some(&d.name) == self.settings.default_device.as_ref());
        (!devices.is_empty()).then(|| devices.swap_remove(chosen.unwrap_or(0)))
    }

    pub fn device(&self, name: &str) -> Result<Device> {
        self.devices().into_iter().find(|d| d.name == name).with_context(|| format!("There is no device named {name}"))
    }

    /// Whether this device can start: its folder, its Android version and some space must be there.
    pub fn check_start(&self, device: &Device) -> Result<()> {
        check_drive(&device.dir)?;
        if !device.dir.join("config.ini").is_file() {
            bail!("The data of {} is missing: {}", device.name, device.dir.display());
        }
        check_drive(&self.settings.images_dir)?;
        if self.installed_revision(&device.image).is_none() {
            bail!("The Android version of {} is not installed: {}", device.name, device.image);
        }
        // Android writes all the time, and a full drive can damage its files.
        let free = fs4::available_space(&device.dir)?;
        if free < START_SPACE {
            let (free, least) = (human(free), human(START_SPACE));
            bail!("Only {free} are free for {}. It needs at least {least}: {}", device.name, device.dir.display());
        }
        Ok(())
    }

    /// Creates a resizable device: one device that can be a phone, foldable, tablet or desktop.
    pub fn create_device(&self, name: &str, image: &str) -> Result<Device> {
        if !valid_name(name) {
            bail!("Use up to 40 letters, digits, dots, dashes or underscores for the name");
        }
        if self.devices().iter().any(|d| d.name.eq_ignore_ascii_case(name)) {
            bail!("A device named {name} already exists");
        }
        if self.installed_revision(image).is_none() {
            bail!("Download the image first: {image}");
        }
        let parts: Vec<&str> = image.split(';').collect();
        let [_, target, tag, abi] = parts[..] else { bail!("Not a system image: {image}") };
        let dir = self.settings.devices_dir.join(format!("{name}.avd"));
        if dir.exists() {
            bail!("{} already exists", dir.display());
        }
        check_drive(&dir)?;
        fs::create_dir_all(&dir).with_context(|| format!("Cannot write to {}", dir.display()))?;
        fs::create_dir_all(self.avd_home())?;
        let arch = if abi == "arm64-v8a" { "arm64" } else { abi };
        // Never the real webcam: a decision of the owner.
        fs::write(
            dir.join("config.ini"),
            format!(
                "AvdId={name}\navd.ini.displayname={name}\nabi.type={abi}\nhw.cpu.arch={arch}\nhw.cpu.ncore=4\n\
                 hw.ramSize=3072\nvm.heapSize=512\ndisk.dataPartition.size=8G\nhw.gpu.enabled=yes\nhw.gpu.mode=auto\n\
                 hw.keyboard=yes\nhw.mainKeys=no\nhw.camera.back=emulated\nhw.camera.front=emulated\nhw.gps=yes\n\
                 hw.gsmModem=yes\nhw.audioInput=no\nhw.initialOrientation=portrait\nhw.device.name=resizable\n\
                 hw.device.manufacturer=Generic\nhw.lcd.width=1080\nhw.lcd.height=2400\nhw.lcd.density=420\n\
                 hw.resizable.configs=phone-0-1080-2400-420, foldable-1-2208-1840-420, tablet-2-1920-1200-240\n\
                 image.sysdir.1=system-images/{target}/{tag}/{abi}/\ntag.id={tag}\nPlayStore.enabled={}\n\
                 showDeviceFrame=no\nfastboot.forceColdBoot=no\n",
                if tag.contains("playstore") { "yes" } else { "no" }
            ),
        )?;
        self.register(name, image, &dir)?;
        self.device(name)
    }

    fn register(&self, name: &str, image: &str, dir: &Path) -> Result<()> {
        fs::create_dir_all(self.avd_home())?;
        let target = image.split(';').nth(1).unwrap_or_default();
        write_atomic(
            &self.avd_home().join(format!("{name}.ini")),
            &format!("avd.ini.encoding=UTF-8\npath={}\ntarget={target}\nforma.image={image}\n", dir.display()),
        )
    }

    /// Finds the engine, images and devices in `folder` and adds the ones Forma does not know yet.
    /// Nothing is copied, moved or changed there. Returns a line for each thing it found.
    pub fn scan(&self, folder: &Path) -> Result<Vec<String>> {
        let folder = full_path(folder)?;
        let mut report = Vec::new();
        let mut open = vec![(folder, 0)];
        while let Some((dir, depth)) = open.pop() {
            if dir.join("config.ini").is_file() && dir.extension().is_some_and(|e| e == "avd") {
                report.extend(self.adopt_device(&dir)?);
            } else if let Some(id) = package_in(&dir) {
                report.extend(self.adopt_package(&id, &dir)?);
            } else if depth < 10 {
                // Links are not followed, so a loop cannot trap the scan.
                let below = fs::read_dir(&dir).into_iter().flatten().flatten();
                open.extend(below.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| (e.path(), depth + 1)));
            }
        }
        report.sort();
        Ok(report)
    }

    fn adopt_device(&self, dir: &Path) -> Result<Option<String>> {
        let ini = read_ini(&dir.join("config.ini"));
        let name = dir.file_stem().and_then(|n| n.to_str()).unwrap_or_default();
        let image = ini
            .get("image.sysdir.1")
            .map(|p| p.replace('\\', "/").trim_matches('/').replace('/', ";"))
            .unwrap_or_default();
        // Android Studio's devices lack the layouts, and Forma would write over their saved state.
        let ours = ini.contains_key("hw.resizable.configs") && ini.get("AvdId").is_some_and(|id| id == name);
        if !ours || !valid_name(name) || image.split(';').count() != 4 || self.package_dir(&image).is_err() {
            return Ok(Some(format!("Skipped {}: Forma did not create it", dir.display())));
        }
        match self.devices().into_iter().find(|d| d.name.eq_ignore_ascii_case(name)) {
            Some(d) if full_path(&d.dir).is_ok_and(|known| known == dir) => return Ok(None),
            Some(d) if d.dir.exists() => {
                return Ok(Some(format!("Skipped {}: another device is named {name}", dir.display())));
            }
            _ => self.register(name, &image, dir)?,
        }
        Ok(Some(format!("Device {name}")))
    }

    fn adopt_package(&self, id: &str, dir: &Path) -> Result<Option<String>> {
        let place = self.package_dir(id)?;
        if self.installed_revision(id).is_some() {
            return Ok(None);
        }
        // A link to a drive that is gone.
        if place.is_symlink() {
            // Windows treats a link to a folder as a folder.
            fs::remove_file(&place).or_else(|_| fs::remove_dir(&place))?;
        }
        fs::create_dir_all(place.parent().context("bad place")?)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir, &place).with_context(|| format!("Cannot link {}", place.display()))?;
        #[cfg(windows)]
        {
            // A symbolic link needs administrator rights there, a junction does not.
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "mklink", "/J"]).arg(&place).arg(dir);
            if !crate::engine::quiet(&mut command).output()?.status.success() {
                bail!("Cannot link {}", place.display());
            }
        }
        Ok(Some(if id == "emulator" { "Android Emulator engine".into() } else { format!("Image {id}") }))
    }

    /// Removes the device and its user data. Callers must have a click by the user.
    pub fn delete_device(&self, name: &str) -> Result<()> {
        let (device, _hold) = self.own_device(name)?;
        fs::remove_dir_all(&device.dir)?;
        fs::remove_file(self.avd_home().join(format!("{name}.ini")))?;
        self.clear_request(name);
        Ok(())
    }

    /// The device, kept from starting. Only ever change a folder that Forma laid out itself.
    pub fn own_device(&self, name: &str) -> Result<(Device, fs::File)> {
        self.device(name)?;
        let hold = crate::engine::hold(self, name)?;
        // Read again: before the hold it could still move.
        let device = self.device(name)?;
        check_drive(&device.dir)?;
        if device.dir.extension().is_none_or(|e| e != "avd") || !device.dir.join("config.ini").is_file() {
            bail!("{} does not look like a device folder", device.dir.display());
        }
        Ok((device, hold))
    }

    /// Removes all apps, files and snapshots; the next start sets Android up again. Callers must have a click by the
    /// user.
    pub fn wipe_device(&self, name: &str) -> Result<()> {
        let (device, _hold) = self.own_device(name)?;
        for entry in fs::read_dir(&device.dir)? {
            let entry = entry?;
            let file = entry.file_name();
            // Forma wrote only the first one; the engine makes all others. A video belongs to the user.
            if file == "config.ini" || file.to_string_lossy().starts_with("forma-recording") {
                continue;
            }
            if file == UP_STATE {
                // Still a device of `forma up`, but with nothing on it.
                fs::write(entry.path(), "{}")?;
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Moves the data of a device into `folder`, also on another drive. The old data goes only after the copy is
    /// complete and in use.
    pub fn move_device(&self, name: &str, folder: &Path) -> Result<()> {
        let (device, _hold) = self.own_device(name)?;
        check_drive(folder)?;
        let folder = full_path(folder)?;
        let to = folder.join(format!("{name}.avd"));
        if to.exists() {
            bail!("{} already exists", to.display());
        }
        if folder.starts_with(full_path(&device.dir)?) {
            bail!("A device cannot move into its own folder");
        }
        // Works within one drive.
        if fs::rename(&device.dir, &to).is_ok() {
            return self.register(name, &device.image, &to).inspect_err(|_| {
                let _ = fs::rename(&to, &device.dir);
            });
        }
        let (size, free) = (size_of(&device.dir)?, fs4::available_space(&folder)?);
        if free < size + START_SPACE {
            bail!("Not enough space in {}: {} needed", folder.display(), human(size + START_SPACE));
        }
        let part = folder.join(format!("{name}.avd.part"));
        if part.exists() {
            fs::remove_dir_all(&part)?;
        }
        let copied = copy_folder(&device.dir, &part)
            .and_then(|()| Ok(fs::rename(&part, &to)?))
            .and_then(|()| self.register(name, &device.image, &to));
        if let Err(e) = copied {
            let _ = fs::remove_dir_all(&part);
            let _ = fs::remove_dir_all(&to);
            return Err(e.context("The device stays where it was"));
        }
        fs::remove_dir_all(&device.dir)
            .with_context(|| format!("The device moved, but its old folder is still there: {}", device.dir.display()))
    }

    /// Removes the saved state, not the apps and files. A later start would otherwise go back to that old moment
    /// and lose everything written since.
    pub fn forget_state(&self, device: &Device) -> Result<()> {
        match fs::remove_dir_all(device.dir.join("snapshots/default_boot")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("Cannot remove the old saved state"),
            _ => Ok(()),
        }
    }

    /// Devices of the first versions have no modem and no GPS, so calls and places do not reach them.
    pub fn add_modem(&self, device: &Device) -> Result<()> {
        let file = device.dir.join("config.ini");
        let old = fs::read_to_string(&file)?;
        let new = old.replace("hw.gsmModem=no", "hw.gsmModem=yes").replace("hw.gps=no", "hw.gps=yes");
        if new == old { Ok(()) } else { write_atomic(&file, &new) }
    }

    /// Asks the user, in the app, to allow deleting a device. Used by the MCP server.
    pub fn request_delete(&self, name: &str) -> Result<()> {
        self.device(name)?;
        fs::write(self.avd_home().join(format!("{name}.delete-request")), "")?;
        Ok(())
    }

    pub fn delete_requested(&self, name: &str) -> bool {
        self.avd_home().join(format!("{name}.delete-request")).exists()
    }

    pub fn clear_request(&self, name: &str) {
        let _ = fs::remove_file(self.avd_home().join(format!("{name}.delete-request")));
    }
}

/// Free space that a device needs at its start.
const START_SPACE: u64 = 2 << 30;

/// An error when `path` is on a drive that is not connected.
pub fn check_drive(path: &Path) -> Result<()> {
    if drive_missing(path, Path::exists) {
        bail!("The drive with {} is not connected", path.display());
    }
    Ok(())
}

/// Linux mounts drives in a few known folders. On Windows a missing drive has no folder at all.
fn drive_missing(path: &Path, exists: impl Fn(&Path) -> bool) -> bool {
    let Some(near) = path.ancestors().find(|a| exists(a)) else { return true };
    let areas = ["/media", "/mnt", "/run/media"].map(Path::new);
    // /media and /run/media hold a folder for each user, and the drives are in there.
    let user = near.parent().is_some_and(|p| p == areas[0] || p == areas[2]);
    near != path && (areas.contains(&near) || user)
}

/// `canonicalize` on Windows gives a form that the engine cannot read.
fn full_path(path: &Path) -> Result<PathBuf> {
    let full = if cfg!(windows) && path.exists() { std::path::absolute(path) } else { path.canonicalize() };
    full.with_context(|| format!("Cannot open {}", path.display()))
}

fn size_of(folder: &Path) -> Result<u64> {
    let mut size = 0;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        size += if entry.file_type()?.is_dir() { size_of(&entry.path())? } else { entry.metadata()?.len() };
    }
    Ok(size)
}

fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to).with_context(|| format!("Cannot write to {}", to.display()))?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (old, new) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            copy_folder(&old, &new)?;
        } else if old.is_file() {
            // Sockets that the engine left behind are no files.
            fs::copy(&old, &new).with_context(|| format!("Cannot copy {}", old.display()))?;
            if new.metadata()?.len() != old.metadata()?.len() {
                bail!("{} was not copied completely", old.display());
            }
            // The original is removed after this, so the copy must be on the drive and not only in memory.
            if let Ok(file) = fs::OpenOptions::new().write(true).open(&new) {
                file.sync_all()?;
            }
        }
    }
    Ok(())
}

/// A new file for a picture or a video of a device, in the user's own folder for them.
pub fn capture_file(device: &str, extension: &str) -> PathBuf {
    let user = directories::UserDirs::new();
    let folder = user.as_ref().and_then(|d| if extension == "png" { d.picture_dir() } else { d.video_dir() });
    let folder = folder.filter(|f| f.is_dir()).map_or_else(std::env::temp_dir, Path::to_path_buf);
    let seconds = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
    folder.join(format!("{device}-{seconds}.{extension}"))
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with(['-', '.'])
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
}

/// The id of the engine or image in exactly this folder.
fn package_in(dir: &Path) -> Option<String> {
    if !dir.join("source.properties").is_file() {
        return None;
    }
    if dir.ends_with("emulator") {
        return Some("emulator".into());
    }
    let parts: Vec<&str> = dir.iter().rev().take(4).filter_map(|p| p.to_str()).collect();
    match parts[..] {
        [abi, tag, target, "system-images"] if dir.join("system.img").is_file() => {
            Some(format!("system-images;{target};{tag};{abi}"))
        }
        _ => None,
    }
}

pub fn read_ini(path: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().into(), v.trim().into()))
        .collect()
}

pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, text)?;
    fs::rename(&temp, path).with_context(|| format!("Cannot write {}", path.display()))
}

fn hash(text: &str) -> String {
    Sha1::digest(text).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const IMAGE: &str = "system-images;android-37.2;google_apis_playstore;x86_64";

    pub fn store(name: &str) -> (Store, PathBuf) {
        let root = std::env::temp_dir().join(format!("forma-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut s = Store::open_at(root.join("config")).unwrap();
        s.settings.images_dir = root.join("images");
        s.settings.devices_dir = root.join("devices");
        (s, root)
    }

    #[test]
    fn device_life_cycle() {
        let (s, root) = store("life");
        assert!(s.create_device("one", IMAGE).is_err(), "needs an installed image");
        let image = s.package_dir(IMAGE).unwrap();
        fs::create_dir_all(&image).unwrap();
        fs::write(image.join(MARKER), "8").unwrap();
        for bad in ["", "-x", "../x", "a b", "a/b", "."] {
            assert!(s.create_device(bad, IMAGE).is_err(), "{bad:?} must be refused");
        }
        let d = s.create_device("one", IMAGE).unwrap();
        assert!(s.create_device("ONE", IMAGE).is_err());
        assert_eq!(s.devices(), vec![d.clone()]);
        assert_eq!(read_ini(&d.dir.join("config.ini"))["hw.camera.back"], "emulated");
        let file = d.dir.join("config.ini");
        let new = fs::read_to_string(&file).unwrap();
        fs::write(&file, new.replace("hw.gsmModem=yes", "hw.gsmModem=no")).unwrap();
        s.add_modem(&d).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), new);
        let (mut s, two) = (s, "two".to_string());
        s.create_device(&two, IMAGE).unwrap();
        assert_eq!(s.default_device(), Some(d.clone()), "the first one without a choice");
        s.settings.default_device = Some(two.clone());
        assert_eq!(s.default_device().unwrap().name, two);
        s.delete_device(&two).unwrap();
        assert_eq!(s.default_device(), Some(d.clone()));
        let state = d.dir.join("snapshots/default_boot");
        fs::create_dir_all(&state).unwrap();
        s.forget_state(&d).unwrap();
        s.forget_state(&d).unwrap();
        assert!(!state.exists() && d.dir.join("config.ini").exists(), "only the saved state goes");
        s.request_delete("one").unwrap();
        assert!(s.delete_requested("one") && d.dir.exists(), "a request deletes nothing");
        s.delete_device("one").unwrap();
        assert!(s.devices().is_empty() && !d.dir.exists() && !s.delete_requested("one"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn wipe_and_move_keep_the_device() {
        let (s, root) = store("move");
        let image = s.package_dir(IMAGE).unwrap();
        fs::create_dir_all(&image).unwrap();
        fs::write(image.join(MARKER), "8").unwrap();
        let old = s.create_device("one", IMAGE).unwrap().dir;
        fs::create_dir_all(old.join("snapshots/mine")).unwrap();
        for file in ["snapshots/mine/ram", "userdata-qemu.img", "forma-recording.webm"] {
            fs::write(old.join(file), file).unwrap();
        }
        let copy = root.join("copy");
        copy_folder(&old, &copy).unwrap();
        assert_eq!(fs::read_to_string(copy.join("snapshots/mine/ram")).unwrap(), "snapshots/mine/ram");
        assert_eq!(size_of(&copy).unwrap(), size_of(&old).unwrap());

        let target = root.join("other");
        assert!(s.move_device("one", &target).is_err(), "the folder must exist");
        fs::create_dir(&target).unwrap();
        assert!(s.move_device("one", &old).is_err() && old.exists(), "not into itself");
        s.move_device("one", &target).unwrap();
        let dir = s.device("one").unwrap().dir;
        assert!(
            dir.starts_with(full_path(&target).unwrap()) && dir.join("userdata-qemu.img").exists() && !old.exists()
        );
        assert!(s.move_device("one", &target).is_err(), "it is there already");

        s.wipe_device("one").unwrap();
        let mut left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["config.ini", "forma-recording.webm"]);

        let hold = crate::engine::hold(&s, "one").unwrap();
        assert!(s.wipe_device("one").is_err() && s.delete_device("one").is_err(), "not while it starts");
        drop(hold);
        s.delete_device("one").unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn notices_a_drive_that_is_not_connected() {
        let missing = |path: &str, there: &[&str]| {
            drive_missing(Path::new(path), |p| p == Path::new("/") || there.contains(&p.to_str().unwrap()))
        };
        assert!(missing("/media/a/Disk/Forma", &["/media", "/media/a"]));
        assert!(missing("/mnt/disk/Forma", &["/mnt"]));
        assert!(!missing("/media/a/Disk/Forma", &["/media", "/media/a", "/media/a/Disk"]));
        assert!(!missing("/home/a/.local/share/forma", &["/home", "/home/a"]), "a folder that Forma still creates");
    }

    #[test]
    #[cfg(unix)]
    fn scan_finds_images_and_devices_of_another_setup() {
        let (old, old_root) = store("scan-old");
        for id in [IMAGE, "emulator"] {
            let dir = old.package_dir(id).unwrap();
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("source.properties"), "Pkg.Revision=8\n").unwrap();
            fs::write(dir.join("system.img"), "").unwrap();
        }
        let device = old.create_device("one", IMAGE).unwrap();
        let foreign = old_root.join("Pixel.avd");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("config.ini"), "AvdId=Pixel\nimage.sysdir.1=system-images/a/b/c/\n").unwrap();

        let (new, new_root) = store("scan-new");
        let report = new.scan(&old_root).unwrap();
        assert_eq!(report.len(), 4, "{report:?}");
        assert_eq!(new.devices(), vec![Device { dir: device.dir.canonicalize().unwrap(), ..device.clone() }]);
        assert_eq!(new.installed_revision(IMAGE).as_deref(), Some("8"));
        assert_eq!(new.scan(&old_root).unwrap().len(), 1, "a second scan only repeats what it skipped");

        // The folder moved, for example to another drive.
        let moved = old_root.with_extension("moved");
        fs::rename(&old_root, &moved).unwrap();
        assert_eq!(new.installed_revision(IMAGE), None);
        assert_eq!(new.scan(&moved).unwrap().len(), 4);
        assert!(new.devices()[0].dir.exists() && new.installed_revision(IMAGE).is_some());
        // A new download replaces only the link.
        fs::remove_dir_all(new.package_dir(IMAGE).unwrap()).unwrap();
        assert!(
            moved
                .join("images/sdk/system-images")
                .join("android-37.2/google_apis_playstore/x86_64/system.img")
                .exists()
        );
        fs::remove_dir_all(moved).unwrap();
        fs::remove_dir_all(new_root).unwrap();
    }

    #[test]
    fn only_one_window_and_it_hears_of_the_second() {
        let (s, root) = store("only");
        let first = s.only_window().unwrap();
        assert!(first.is_some() && !s.window_wanted());
        assert!(s.only_window().unwrap().is_none());
        assert!(s.window_wanted() && !s.window_wanted());
        drop(first);
        assert!(s.only_window().unwrap().is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn licence_counts_only_for_the_accepted_text() {
        let (mut s, root) = store("licence");
        s.accept("l", "terms").unwrap();
        let again = Store::open_at(root.join("config")).unwrap();
        assert!(again.accepted("l", "terms") && !again.accepted("l", "new terms"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn flavours_share_folders_and_keep_their_own_settings() {
        let (_, root) = store("flavours");
        let open = |own| Store::open_as(root.join("config"), own).unwrap();
        let dev = Some("settings-dev.json");
        let mut prod_window = open(None);
        prod_window.settings.sound = Sound::Always;
        prod_window.save().unwrap();
        let mut dev_window = open(dev);
        assert!(dev_window.settings.sound == Sound::Always, "starts with the settings of prod");

        // Both windows are open and change different things.
        dev_window.settings.images_dir = "/new/images".into();
        dev_window.settings.sound = Sound::Never;
        dev_window.settings.default_device = Some("two".into());
        dev_window.save().unwrap();
        prod_window.settings.save_state = false;
        prod_window.save().unwrap();

        let (prod, dev) = (open(None).settings, open(dev).settings);
        assert_eq!(
            (prod.images_dir.as_path(), dev.images_dir.as_path()),
            (Path::new("/new/images"), Path::new("/new/images"))
        );
        assert!(prod.sound == Sound::Always && dev.sound == Sound::Never);
        assert!(!prod.save_state && dev.save_state);
        assert_eq!((prod.default_device, dev.default_device.as_deref()), (None, Some("two")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn older_settings_keep_saving_the_state() {
        let (mut s, root) = store("state");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config/settings.json"), r#"{"accepted": {}}"#).unwrap();
        let old = Store::open_at(root.join("config")).unwrap().settings;
        assert!(old.save_state && old.sound.plays(false) && !old.sound.plays(true));
        assert!(Sound::Always.plays(true) && !Sound::Never.plays(false));
        s.settings.save_state = false;
        s.save().unwrap();
        assert!(!Store::open_at(root.join("config")).unwrap().settings.save_state);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn package_id_cannot_leave_the_folder() {
        let (s, _) = store("path");
        for bad in ["", "..", "a;../..;b", "/etc"] {
            assert!(s.package_dir(bad).is_err(), "{bad:?}");
        }
    }
}

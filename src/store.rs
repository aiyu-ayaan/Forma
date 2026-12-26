//! Settings, folders and virtual devices on disk.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Written into a package folder once it is complete; holds the revision.
pub const MARKER: &str = "forma.revision";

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
            default_device: None,
        }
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
    pub settings: Settings,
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
        let file = config_dir.join("settings.json");
        let settings = match fs::read_to_string(&file) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} is damaged", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e).with_context(|| format!("Cannot read {}", file.display())),
        };
        Ok(Self { config_dir, settings })
    }

    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(self.avd_home())?;
        write_atomic(&self.config_dir.join("settings.json"), &serde_json::to_string_pretty(&self.settings)?)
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
        let folder = folder.canonicalize().with_context(|| format!("Cannot open {}", folder.display()))?;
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
        let image = ini.get("image.sysdir.1").map(|p| p.trim_matches('/').replace('/', ";")).unwrap_or_default();
        // Android Studio's devices lack the layouts, and Forma would write over their saved state.
        let ours = ini.contains_key("hw.resizable.configs") && ini.get("AvdId").is_some_and(|id| id == name);
        if !ours || !valid_name(name) || image.split(';').count() != 4 || self.package_dir(&image).is_err() {
            return Ok(Some(format!("Skipped {}: Forma did not create it", dir.display())));
        }
        match self.devices().into_iter().find(|d| d.name.eq_ignore_ascii_case(name)) {
            Some(d) if d.dir.canonicalize().is_ok_and(|known| known == dir) => return Ok(None),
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
            fs::remove_file(&place)?;
        }
        fs::create_dir_all(place.parent().context("bad place")?)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir, &place).with_context(|| format!("Cannot link {}", place.display()))?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(dir, &place).with_context(|| format!("Cannot link {}", place.display()))?;
        Ok(Some(if id == "emulator" { "Android Emulator engine".into() } else { format!("Image {id}") }))
    }

    /// Removes the device and its user data. Callers must have a click by the user.
    pub fn delete_device(&self, name: &str) -> Result<()> {
        let device = self.device(name)?;
        // Only ever remove a folder that Forma laid out itself.
        if device.dir.extension().is_none_or(|e| e != "avd") || !device.dir.join("config.ini").is_file() {
            bail!("{} does not look like a device folder", device.dir.display());
        }
        fs::remove_dir_all(&device.dir)?;
        fs::remove_file(self.avd_home().join(format!("{name}.ini")))?;
        self.clear_request(name);
        Ok(())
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

fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, text)?;
    fs::rename(&temp, path).with_context(|| format!("Cannot write {}", path.display()))
}

fn hash(text: &str) -> String {
    Sha1::digest(text).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &str = "system-images;android-37.2;google_apis_playstore;x86_64";

    fn store(name: &str) -> (Store, PathBuf) {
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
    fn licence_counts_only_for_the_accepted_text() {
        let (mut s, root) = store("licence");
        s.accept("l", "terms").unwrap();
        let again = Store::open_at(root.join("config")).unwrap();
        assert!(again.accepted("l", "terms") && !again.accepted("l", "new terms"));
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

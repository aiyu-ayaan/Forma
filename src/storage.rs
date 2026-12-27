//! How much space Forma uses on the drives, and how to free some.

use crate::store::{Store, check_drive};
use anyhow::{Context, Result, bail};
use std::fs::{self, File, Metadata};
use std::path::Path;

#[derive(Clone, Default)]
pub struct Usage {
    pub engine: u64,
    pub images: Vec<Image>,
    pub devices: Vec<Data>,
    /// Unfinished downloads.
    pub downloads: u64,
}

#[derive(Clone)]
pub struct Image {
    pub id: String,
    pub size: u64,
    /// Only a link to files of another program or folder.
    pub linked: bool,
    pub users: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Data {
    pub name: String,
    /// Apps, files and what the engine needs for them.
    pub files: u64,
    /// The state for the quick boot.
    pub state: u64,
    /// Snapshots that the user saved.
    pub snapshots: u64,
    pub cache: u64,
}

impl Data {
    pub fn total(&self) -> u64 {
        self.files + self.state + self.snapshots + self.cache
    }

    /// What `clear_device` removes. The snapshots of the user need the cache.
    pub fn clearable(&self) -> u64 {
        self.state + if self.snapshots == 0 { self.cache } else { 0 }
    }
}

impl Usage {
    pub fn total(&self) -> u64 {
        let images = self.images.iter().filter(|i| !i.linked).map(|i| i.size).sum::<u64>();
        self.engine + images + self.devices.iter().map(Data::total).sum::<u64>() + self.downloads
    }

    pub fn unused(&self) -> impl Iterator<Item = &Image> {
        self.images.iter().filter(|i| i.users.is_empty() && !i.linked)
    }
}

/// Space on the drive, which for a file with gaps is less than its length.
fn on_drive(meta: &Metadata) -> u64 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::blocks(meta) * 512;
    #[cfg(not(unix))]
    meta.len()
}

/// Files that vanish or cannot be read count as nothing. Links are not followed.
fn size(path: &Path) -> u64 {
    match path.symlink_metadata() {
        Ok(m) if m.is_dir() => below(path).iter().map(|p| size(p)).sum(),
        Ok(m) => on_drive(&m),
        Err(_) => 0,
    }
}

fn below(folder: &Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect()
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

fn is_cache(name: &str) -> bool {
    name.starts_with("cache.img")
}

impl Store {
    pub fn usage(&self) -> Usage {
        let sdk = self.sdk_dir();
        let devices = self.devices();
        let mut images = Vec::new();
        for target in below(&sdk.join("system-images")) {
            for place in below(&target).iter().flat_map(|tag| below(tag)) {
                let parts: Vec<&str> = place.iter().rev().take(4).filter_map(|p| p.to_str()).collect();
                let id = parts.into_iter().rev().collect::<Vec<_>>().join(";");
                if self.installed_revision(&id).is_none() {
                    continue;
                }
                let linked = place.is_symlink();
                images.push(Image {
                    size: size(&if linked { place.canonicalize().unwrap_or(place) } else { place }),
                    linked,
                    users: devices.iter().filter(|d| d.image == id).map(|d| d.name.clone()).collect(),
                    id,
                });
            }
        }
        images.sort_by(|a, b| b.id.cmp(&a.id));
        let devices = devices
            .iter()
            .map(|d| {
                let mut data = Data { name: d.name.clone(), ..Data::default() };
                for path in below(&d.dir) {
                    match file_name(&path) {
                        "snapshots" => {
                            for snapshot in below(&path) {
                                let part = size(&snapshot);
                                if file_name(&snapshot) == "default_boot" {
                                    data.state += part;
                                } else {
                                    data.snapshots += part;
                                }
                            }
                        }
                        name if is_cache(name) => data.cache += size(&path),
                        _ => data.files += size(&path),
                    }
                }
                data
            })
            .collect();
        Usage { engine: size(&sdk.join("emulator")), images, devices, downloads: size(&self.downloads_dir()) }
    }

    /// Removes the saved state and the cache of a stopped device. Apps, files and the user's snapshots stay.
    pub fn clear_device(&self, name: &str) -> Result<()> {
        let (device, _hold) = self.own_device(name)?;
        self.forget_state(&device)?;
        // A snapshot covers all drives of the device, so it cannot load without this one.
        if below(&device.dir.join("snapshots")).iter().any(|p| p.is_dir()) {
            return Ok(());
        }
        for path in below(&device.dir).iter().filter(|p| is_cache(file_name(p))) {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Removes an Android version that no device uses. For a linked one only the link goes.
    pub fn remove_image(&self, id: &str) -> Result<()> {
        let place = self.package_dir(id)?;
        check_drive(&place)?;
        if !id.starts_with("system-images;") {
            bail!("Not a system image: {id}");
        }
        if let Some(d) = self.devices().iter().find(|d| d.image == id) {
            bail!("{} needs this Android version. Delete that device first", d.name);
        }
        let _lock = self.download_lock(id)?;
        if place.is_symlink() {
            return fs::remove_file(&place).or_else(|_| fs::remove_dir(&place)).context("Cannot remove the link");
        }
        fs::remove_dir_all(&place).with_context(|| format!("Cannot remove {}", place.display()))
    }

    /// Kept while a package is downloaded or changed.
    pub fn download_lock(&self, id: &str) -> Result<File> {
        fs::create_dir_all(self.downloads_dir())?;
        let lock = File::create(self.downloads_dir().join(format!("{}.lock", id.replace(';', "_"))))?;
        if lock.try_lock().is_err() {
            bail!("This download is already running in another Forma process");
        }
        Ok(lock)
    }

    /// Removes the parts of paused and failed downloads. One that runs now stays.
    pub fn clear_downloads(&self) -> Result<()> {
        let all = below(&self.downloads_dir());
        for name in all.iter().filter_map(|p| file_name(p).strip_suffix(".lock")) {
            let Ok(_lock) = self.download_lock(name) else { continue };
            for path in &all {
                let file = file_name(path);
                if file == format!("{name}.unpack") {
                    fs::remove_dir_all(path)?;
                } else if file.strip_prefix(name).is_some_and(|f| f.starts_with('-') && f.ends_with(".part")) {
                    fs::remove_file(path)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{MARKER, tests::store};

    #[test]
    fn measures_and_frees_only_what_it_may() {
        let (s, root) = store("space");
        let [used, unused] = ["37.2", "36"].map(|v| format!("system-images;android-{v};google_apis_playstore;x86_64"));
        for id in [&used, &unused] {
            let place = s.package_dir(id).unwrap();
            fs::create_dir_all(&place).unwrap();
            fs::write(place.join(MARKER), "8").unwrap();
        }
        let dir = s.create_device("one", &used).unwrap().dir;
        let big = vec![1; 50_000];
        for file in ["snapshots/default_boot/ram", "snapshots/mine/ram", "cache.img", "userdata-qemu.img"] {
            fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
            fs::write(dir.join(file), &big).unwrap();
        }
        let u = s.usage();
        assert_eq!(u.unused().map(|i| &i.id).collect::<Vec<_>>(), [&unused]);
        assert_eq!(u.images.len(), 2);
        let d = &u.devices[0];
        assert!([d.files, d.state, d.snapshots, d.cache].iter().all(|n| *n >= 50_000) && d.clearable() == d.state);

        s.clear_device("one").unwrap();
        assert!(!dir.join("snapshots/default_boot").exists() && dir.join("cache.img").exists(), "a snapshot needs it");
        fs::remove_dir_all(dir.join("snapshots/mine")).unwrap();
        s.clear_device("one").unwrap();
        assert!(!dir.join("cache.img").exists() && dir.join("userdata-qemu.img").exists());

        assert!(s.remove_image(&used).is_err() && s.remove_image("emulator").is_err());
        s.remove_image(&unused).unwrap();
        assert!(s.package_dir(&used).unwrap().exists() && !s.package_dir(&unused).unwrap().exists());

        let downloads = s.downloads_dir();
        fs::write(downloads.join("a-12.part"), "x").unwrap();
        fs::write(downloads.join("b-12.part"), "x").unwrap();
        fs::write(downloads.join("mine.txt"), "x").unwrap();
        drop(s.download_lock("a").unwrap());
        let running = s.download_lock("b").unwrap();
        s.clear_downloads().unwrap();
        let left = |f: &str| downloads.join(f).exists();
        assert!(!left("a-12.part") && left("b-12.part") && left("mine.txt"));
        // Windows keeps a folder while a file in it is open.
        drop(running);
        fs::remove_dir_all(root).unwrap();
    }
}

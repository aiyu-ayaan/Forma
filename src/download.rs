//! Resumable, checked downloads that end in an unpacked package.

use crate::catalog::{Catalog, Package};
use crate::store::Store;
use anyhow::{Context, Result, bail};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Downloading,
    Checking,
    Unpacking,
    /// A program of Google sets itself up.
    Finishing,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub bytes_per_second: f64,
}

#[derive(Default)]
pub struct Control {
    pub cancel: AtomicBool,
    pub progress: Mutex<Progress>,
}

impl Control {
    fn update(&self, change: impl FnOnce(&mut Progress)) {
        change(&mut self.progress.lock().unwrap());
    }

    pub fn snapshot(&self) -> Progress {
        *self.progress.lock().unwrap()
    }
}

/// One running or finished download, shared by the window and the MCP server.
#[derive(Default)]
pub struct Job {
    pub control: Control,
    /// What is being installed right now; an image may bring the engine along.
    pub current: Mutex<String>,
    /// `None` while the job runs.
    pub result: Mutex<Option<Result<(), String>>>,
}

#[derive(Clone, Default)]
pub struct Jobs(Arc<Mutex<HashMap<String, Arc<Job>>>>);

impl Jobs {
    pub fn get(&self, id: &str) -> Option<Arc<Job>> {
        self.0.lock().unwrap().get(id).cloned()
    }

    pub fn all(&self) -> Vec<(String, Arc<Job>)> {
        self.0.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Installs an image in the background, and the engine first when it is missing or old.
    pub fn start(&self, store: &Store, catalog: &Catalog, id: &str) -> Result<()> {
        let needed = needed(store, catalog, id)?;
        for p in &needed {
            let text = catalog.licences.get(&p.licence).context("Google's list has no licence text")?;
            if !store.accepted(&p.licence, text) {
                bail!("Accept Google's licence in the Forma window first ({})", p.licence);
            }
        }
        let store = store.clone();
        let cli = id == crate::android::ID;
        self.run(id, move |job| {
            for p in &needed {
                *job.current.lock().unwrap() = p.title();
                install(&store, p, &job.control)?;
            }
            if cli {
                *job.current.lock().unwrap() = "Google's Android CLI, main program".into();
                job.control.update(|p| p.phase = Phase::Finishing);
                crate::android::finish(&store)?;
            }
            Ok(())
        });
        Ok(())
    }

    /// Does `work` in the background, unless the same job runs already.
    pub fn run(&self, id: &str, work: impl FnOnce(&Job) -> Result<()> + Send + 'static) {
        let mut jobs = self.0.lock().unwrap();
        if jobs.get(id).is_some_and(|j| j.result.lock().unwrap().is_none()) {
            return;
        }
        let job = Arc::new(Job::default());
        jobs.insert(id.into(), job.clone());
        std::thread::spawn(move || {
            let result = work(&job).map_err(|e| format!("{e:#}"));
            *job.result.lock().unwrap() = Some(result);
        });
    }
}

/// The packages that must be installed before `id` can run, in order.
pub fn needed(store: &Store, catalog: &Catalog, id: &str) -> Result<Vec<Package>> {
    let image = catalog.find(id).with_context(|| format!("Google's list has no {id}"))?;
    if id == crate::android::ID {
        // With the newest package only the main program can be older; `android::finish` updates it.
        let have = store.installed_revision(id).map(|r| crate::catalog::numbers(&r));
        return Ok(have.is_none_or(|h| h < image.revision).then(|| image.clone()).into_iter().collect());
    }
    let engine = catalog.engine.as_ref().context("Google's list has no engine")?;
    if image.min_engine > engine.revision {
        bail!("{} needs a newer engine than Google's list offers", image.title());
    }
    let have = store.installed_revision(&engine.id).map(|r| crate::catalog::numbers(&r));
    let mut list = Vec::new();
    if have.is_none_or(|h| h < image.min_engine) {
        list.push(engine.clone());
    }
    // Layouts, apps, files and logs go through adb.
    if crate::engine::find_adb(&store.sdk_dir()).is_none() {
        list.extend(catalog.tools.clone());
    }
    if image.id != engine.id {
        list.push(image.clone());
    }
    Ok(list)
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// Downloads, checks and unpacks `package`. A stopped download continues where it ended.
pub fn install(store: &Store, package: &Package, control: &Control) -> Result<()> {
    let target = store.package_dir(&package.id)?;
    let work = store.downloads_dir();
    crate::store::check_drive(&work)?;
    fs::create_dir_all(&work).with_context(|| format!("Cannot write to {}", work.display()))?;
    let name = package.id.replace(';', "_");

    let _lock = store.download_lock(&package.id)?;
    // The archive and its unpacked files exist side by side for a moment.
    let free = fs4::available_space(&work)?;
    if free < package.size * 5 {
        bail!("Not enough space in {}: {} needed", work.display(), human(package.size * 5));
    }

    let part = work.join(format!("{name}-{}.part", package.sha1));
    get(&package.url, package.size, &package.sha1, &part, control)?;

    let unpacked = work.join(format!("{name}.unpack"));
    control.update(|p| p.phase = Phase::Unpacking);
    if unpacked.exists() {
        fs::remove_dir_all(&unpacked)?;
    }
    zip::ZipArchive::new(File::open(&part)?)?.extract(&unpacked).context("Could not unpack the archive")?;
    // Google's archives hold exactly one top folder.
    let root = fs::read_dir(&unpacked)?
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| p.is_dir())
        .context("The archive is empty")?;
    fs::write(root.join(crate::store::MARKER), crate::catalog::dotted(&package.revision))?;
    fs::create_dir_all(target.parent().context("bad target")?)?;
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(&root, &target)?;
    fs::remove_dir_all(&unpacked)?;
    fs::remove_file(&part)?;
    Ok(())
}

/// Brings `part` to its full size and checks it. A wrong file is removed, so the next try starts clean.
pub fn get(url: &str, size: u64, sum: &str, part: &Path, control: &Control) -> Result<()> {
    let mut have = part.metadata().map_or(0, |m| m.len());
    control.update(|p| *p = Progress { done: have, total: size, ..Default::default() });
    if have < size {
        // The server otherwise answers with gzip, and a range of a gzip stream cannot be unpacked.
        let mut request = agent().get(url).header("Accept-Encoding", "identity");
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let response = request.call().context("The download could not start")?;
        let resumed = response.status() == 206;
        let mut file = if resumed {
            OpenOptions::new().append(true).open(part)?
        } else {
            have = 0;
            File::create(part)?
        };
        let mut body = response.into_body().into_reader();
        let mut buffer = vec![0; 256 * 1024];
        let (start, from) = (Instant::now(), have);
        loop {
            if control.cancel.load(Ordering::Relaxed) {
                bail!("Paused");
            }
            let n = body.read(&mut buffer).context("The connection was lost. Resume to continue")?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n]).context("Could not write the download")?;
            have += n as u64;
            let speed = (have - from) as f64 / start.elapsed().as_secs_f64().max(0.1);
            control.update(|p| (p.done, p.bytes_per_second) = (have, speed));
        }
        file.sync_all()?;
        if have < size {
            bail!("The connection was lost. Resume to continue");
        }
    }

    control.update(|p| p.phase = Phase::Checking);
    // Google gives a SHA-1, GitHub a SHA-256.
    let found = if sum.len() == 64 { sha256(part)? } else { hash_file(part)? };
    if found != sum {
        fs::remove_file(part)?;
        bail!("The checksum does not match. The file was removed, download it again");
    }
    Ok(())
}

fn sha256(file: &Path) -> Result<String> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut file = File::open(file)?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(hash.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect());
        }
        hash.update(&buffer[..n]);
    }
}

/// SHA-1 of a file, as Google's list gives it.
pub fn hash_file(file: &Path) -> Result<String> {
    let mut hash = Sha1::new();
    std::io::copy(&mut File::open(file).with_context(|| format!("Cannot read {}", file.display()))?, &mut hash)?;
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn human(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{:.0} MB", bytes as f64 / 1e6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Serves `data` once, honouring the Range header, and returns the request it got.
    fn serve(data: &'static [u8]) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f.zip", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            let n = s.read(&mut buf).unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
            let from = request.split("bytes=").nth(1).and_then(|r| r.split('-').next()?.parse::<usize>().ok());
            let (status, body) = match from {
                Some(f) => ("206 Partial Content", &data[f..]),
                None => ("200 OK", data),
            };
            write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            s.write_all(body).unwrap();
            request
        });
        (url, handle)
    }

    const HELLO_SHA1: &str = "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d";

    #[test]
    fn resumes_a_partial_file() {
        let part = std::env::temp_dir().join(format!("forma-resume-{}", std::process::id()));
        fs::write(&part, "he").unwrap();
        let (url, server) = serve(b"hello");
        get(&url, 5, HELLO_SHA1, &part, &Control::default()).unwrap();
        let request = server.join().unwrap();
        assert!(request.contains("range: bytes=2-") && request.contains("accept-encoding: identity"), "{request}");
        assert_eq!(fs::read(&part).unwrap(), b"hello");
        fs::remove_file(part).unwrap();
    }

    #[test]
    fn removes_a_file_with_a_wrong_checksum() {
        let part = std::env::temp_dir().join(format!("forma-bad-{}", std::process::id()));
        let (url, server) = serve(b"hellO");
        let error = get(&url, 5, HELLO_SHA1, &part, &Control::default()).unwrap_err();
        server.join().unwrap();
        assert!(error.to_string().contains("checksum"));
        assert!(!part.exists());
    }
}

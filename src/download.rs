//! Resumable, checked downloads that end in an unpacked package.

use crate::catalog::Package;
use crate::store::Store;
use anyhow::{Context, Result, bail};
use sha1::{Digest, Sha1};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Downloading,
    Checking,
    Unpacking,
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
    fs::create_dir_all(&work).with_context(|| format!("Cannot write to {}", work.display()))?;
    let name = package.id.replace(';', "_");

    let lock = File::create(work.join(format!("{name}.lock")))?;
    if lock.try_lock().is_err() {
        bail!("This download is already running in another Forma process");
    }
    // The archive and its unpacked files exist side by side for a moment.
    let free = fs4::available_space(&work)?;
    if free < package.size * 5 {
        bail!("Not enough space in {}: {} needed", work.display(), human(package.size * 5));
    }

    let part = work.join(format!("{name}-{}.part", package.sha1));
    fetch(package, &part, control)?;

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
fn fetch(package: &Package, part: &Path, control: &Control) -> Result<()> {
    let mut have = part.metadata().map_or(0, |m| m.len());
    control.update(|p| *p = Progress { done: have, total: package.size, ..Default::default() });
    if have < package.size {
        let mut request = agent().get(&package.url);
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
        if have < package.size {
            bail!("The connection was lost. Resume to continue");
        }
    }

    control.update(|p| p.phase = Phase::Checking);
    let mut hash = Sha1::new();
    std::io::copy(&mut File::open(part)?, &mut hash)?;
    let found: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if found != package.sha1 {
        fs::remove_file(part)?;
        bail!("The checksum does not match Google's list. The file was removed, download it again");
    }
    Ok(())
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
            let from = request
                .split("bytes=")
                .nth(1)
                .and_then(|r| r.split('-').next()?.parse::<usize>().ok());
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

    fn package(url: String, size: u64, sha1: &str) -> Package {
        Package {
            id: "emulator".into(),
            api: String::new(),
            revision: vec![1],
            size,
            sha1: sha1.into(),
            url,
            licence: "l".into(),
            play_store: false,
            min_engine: vec![],
            special: false,
        }
    }

    const HELLO_SHA1: &str = "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d";

    #[test]
    fn resumes_a_partial_file() {
        let part = std::env::temp_dir().join(format!("forma-resume-{}", std::process::id()));
        fs::write(&part, "he").unwrap();
        let (url, server) = serve(b"hello");
        fetch(&package(url, 5, HELLO_SHA1), &part, &Control::default()).unwrap();
        assert!(server.join().unwrap().contains("range: bytes=2-"));
        assert_eq!(fs::read(&part).unwrap(), b"hello");
        fs::remove_file(part).unwrap();
    }

    #[test]
    fn removes_a_file_with_a_wrong_checksum() {
        let part = std::env::temp_dir().join(format!("forma-bad-{}", std::process::id()));
        let (url, server) = serve(b"hellO");
        let error = fetch(&package(url, 5, HELLO_SHA1), &part, &Control::default()).unwrap_err();
        server.join().unwrap();
        assert!(error.to_string().contains("checksum"));
        assert!(!part.exists());
    }
}

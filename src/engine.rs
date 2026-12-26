//! Starts Google's emulator engine without its window and controls it over gRPC.

use crate::store::{Device, Store, read_ini};
use anyhow::{Context, Result, bail};
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tonic::metadata::MetadataValue;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;
use tonic::{Request, Status};

pub mod api {
    #![allow(clippy::all)]
    tonic::include_proto!("android.emulation.control");
}
use api::emulator_controller_client::EmulatorControllerClient;
use api::keyboard_event::KeyEventType;

/// Name, width and height of each layout, in the order of the engine's display modes.
pub const LAYOUTS: [(&str, i32, i32); 4] =
    [("Phone", 1080, 2400), ("Foldable", 2208, 1840), ("Tablet", 1920, 1200), ("Desktop", 1920, 1080)];

/// A device that runs now, as the engine itself announces it to programs of the same user.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub name: String,
    pub serial: String,
    pid: u32,
    grpc_port: u16,
    token: String,
}

fn announce_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Temp/avd/running"))
    } else {
        Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("avd/running"))
    }
}

/// Running devices that belong to this Forma setup.
pub fn running(devices: &[Device]) -> Vec<Running> {
    let files = announce_dir().and_then(|d| fs::read_dir(d).ok());
    files
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let path = e.ok()?.path();
            let pid: u32 = path.file_stem()?.to_str()?.strip_prefix("pid_")?.parse().ok()?;
            let ini = read_ini(&path);
            let name = ini.get("avd.id").or(ini.get("avd.name"))?;
            devices
                .iter()
                .find(|d| &d.name == name && ini.get("avd.dir").is_some_and(|p| d.dir == PathBuf::from(p)))?;
            // A crashed engine leaves its file behind.
            if cfg!(target_os = "linux") && !PathBuf::from(format!("/proc/{pid}")).exists() {
                return None;
            }
            Some(Running {
                name: name.clone(),
                serial: format!("emulator-{}", ini.get("port.serial")?),
                pid,
                grpc_port: ini.get("grpc.port")?.parse().ok()?,
                token: ini.get("grpc.token")?.clone(),
            })
        })
        .collect()
}

pub fn find(store: &Store, name: &str) -> Result<Running> {
    store.device(name)?;
    running(&store.devices()).into_iter().find(|r| r.name == name).with_context(|| format!("{name} is not running"))
}

/// Starts a device and waits until the engine answers. Android itself still boots after that.
pub fn start(store: &Store, name: &str) -> Result<Running> {
    let device = store.device(name)?;
    if let Ok(r) = find(store, name) {
        return Ok(r);
    }
    if !device.dir.join("config.ini").is_file() {
        bail!("The data of {name} is missing. Is the drive with {} connected?", device.dir.display());
    }
    let sdk = store.sdk_dir();
    let exe = sdk.join("emulator").join(if cfg!(windows) { "emulator.exe" } else { "emulator" });
    if !exe.is_file() {
        bail!("The emulator engine is not installed. Download an Android version first");
    }
    // The engine refuses a folder without these two.
    for d in ["platforms", "platform-tools"] {
        fs::create_dir_all(sdk.join(d))?;
    }
    let log = store.avd_home().join(format!("{name}.log"));
    let out = File::create(&log)?;
    let mut command = Command::new(exe);
    command
        .args(["-avd", name, "-no-window", "-grpc-use-token", "-no-metrics", "-no-boot-anim"])
        .args(["-crash-report-mode", "never"])
        .env("ANDROID_HOME", &sdk)
        .env("ANDROID_SDK_ROOT", &sdk)
        .env("ANDROID_AVD_HOME", store.avd_home())
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);
    // Devices outlive the Forma process that started them, also when its terminal closes.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().context("The engine could not start")?;
    let began = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("The engine stopped ({status}). {}", last_error(&fs::read_to_string(&log).unwrap_or_default()));
        }
        if let Ok(r) = find(store, name) {
            std::thread::spawn(move || child.wait());
            return Ok(r);
        }
        if began.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("The engine did not answer within 60 seconds. Details: {}", log.display());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn last_error(log: &str) -> String {
    let find = |word: &str| log.lines().rev().find(|l| l.contains(word)).map(str::trim);
    find("FATAL").or(find("ERROR")).or(log.lines().last()).unwrap_or("It gave no reason").into()
}

type Auth = Box<dyn FnMut(Request<()>) -> Result<Request<()>, Status> + Send>;

pub struct Control(EmulatorControllerClient<InterceptedService<Channel, Auth>>);

impl Control {
    pub async fn connect(r: &Running) -> Result<Self> {
        let channel = Channel::from_shared(format!("http://127.0.0.1:{}", r.grpc_port))?
            .connect_timeout(Duration::from_secs(5))
            .connect()
            .await
            .context("The engine does not answer")?;
        let token: MetadataValue<_> = format!("Bearer {}", r.token).parse()?;
        let auth: Auth = Box::new(move |mut request| {
            request.metadata_mut().insert("authorization", token.clone());
            Ok(request)
        });
        Ok(Self(EmulatorControllerClient::with_interceptor(channel, auth).max_decoding_message_size(64 << 20)))
    }

    pub async fn booted(&mut self) -> Result<bool> {
        Ok(self.0.get_status(()).await?.into_inner().booted)
    }

    pub async fn screenshot(&mut self) -> Result<Vec<u8>> {
        let format = api::ImageFormat { format: api::image_format::ImgFormat::Png as i32, ..Default::default() };
        Ok(self.0.get_screenshot(format).await?.into_inner().image)
    }

    /// Frames as RGB bytes, at most `side` pixels in each direction. Sends one only when the screen changes.
    pub async fn screen(&mut self, side: u32) -> Result<tonic::Streaming<api::Image>> {
        let format = api::ImageFormat {
            format: api::image_format::ImgFormat::Rgb888 as i32,
            width: side,
            height: side,
            ..Default::default()
        };
        Ok(self.0.stream_screenshot(format).await?.into_inner())
    }

    /// `x` and `y` are device pixels of the unrotated screen.
    pub async fn touch(&mut self, x: i32, y: i32, down: bool) -> Result<()> {
        let touch = api::Touch { x, y, pressure: if down { 1024 } else { 0 }, ..Default::default() };
        self.0.send_touch(api::TouchEvent { touches: vec![touch], display: 0 }).await?;
        Ok(())
    }

    pub async fn swipe(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        const STEPS: i32 = 20;
        for i in 0..=STEPS {
            let at = |a: i32, b: i32| a + (b - a) * i / STEPS;
            self.touch(at(from.0, to.0), at(from.1, to.1), true).await?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        self.touch(to.0, to.1, false).await
    }

    /// A key by its web name, for example `GoHome`, `GoBack`, `AppSwitch`, `Power` or `Enter`.
    pub async fn key(&mut self, key: &str) -> Result<()> {
        let event =
            api::KeyboardEvent { key: key.into(), event_type: KeyEventType::Keypress as i32, ..Default::default() };
        self.0.send_key(event).await?;
        Ok(())
    }

    pub async fn text(&mut self, text: &str) -> Result<()> {
        self.0.send_key(api::KeyboardEvent { text: text.into(), ..Default::default() }).await?;
        Ok(())
    }

    pub async fn layout(&mut self) -> Result<usize> {
        Ok(self.0.get_display_mode(()).await?.into_inner().value as usize)
    }

    pub async fn set_layout(&mut self, layout: usize) -> Result<()> {
        self.0.set_display_mode(api::DisplayMode { value: layout as i32 }).await?;
        Ok(())
    }

    /// Turns the device; `quarter` counts quarter turns to the left.
    pub async fn rotate(&mut self, quarter: i32) -> Result<()> {
        let value = api::PhysicalModelValue {
            target: api::physical_model_value::PhysicalType::Rotation as i32,
            value: Some(api::ParameterValue { data: vec![0.0, 0.0, [0.0, 90.0, 180.0, -90.0][quarter as usize % 4]] }),
            ..Default::default()
        };
        self.0.set_physical_model(value).await?;
        Ok(())
    }

    pub async fn shut_down(&mut self) -> Result<()> {
        self.0.set_vm_state(api::VmRunState { state: api::vm_run_state::RunState::Shutdown as i32 }).await?;
        Ok(())
    }
}

/// Runs adb for one device and returns what it printed.
pub fn adb(r: &Running, args: &[&str]) -> Result<Vec<u8>> {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let own = std::env::var_os("ANDROID_HOME").map(|h| PathBuf::from(h).join("platform-tools").join(name));
    let exe = own.filter(|p| p.is_file()).unwrap_or_else(|| name.into());
    let Output { status, stdout, stderr } = Command::new(exe)
        .args(["-s", &r.serial])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("adb was not found. Install Android platform-tools")?;
    if !status.success() {
        let text = if stderr.is_empty() { &stdout } else { &stderr };
        bail!("adb: {}", String::from_utf8_lossy(text).trim());
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_line_that_explains_the_failure() {
        let log = "INFO | start\nFATAL | Broken AVD system path\nINFO | bye";
        assert_eq!(last_error(log), "FATAL | Broken AVD system path");
        assert_eq!(last_error(""), "It gave no reason");
    }
}

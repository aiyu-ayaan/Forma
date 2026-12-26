//! MCP server over stdin and stdout. It opens no network port, so only the program that started it can use it.

use crate::catalog::{Catalog, dotted};
use crate::download::{Jobs, Phase, human};
use crate::engine::{self, Control, LAYOUTS};
use crate::store::Store;
use anyhow::{Context, Result};
use base64::Engine;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::OnceCell;

#[derive(Default)]
struct Server {
    catalog: OnceCell<Catalog>,
    jobs: Jobs,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ListImages {
    /// Also list beta, canary, extension and 16 KB page size builds.
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ImageId {
    /// Image id from list_images.
    image: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Name {
    /// Device name from list_devices.
    device: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct CreateDevice {
    /// New name: letters, digits, dots, dashes and underscores.
    name: String,
    /// Installed image id from list_images.
    image: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SetLayout {
    device: String,
    /// phone, foldable, tablet or desktop.
    layout: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct InstallApk {
    device: String,
    /// Full path of the APK file on this computer.
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Input {
    device: String,
    /// Tap at [x, y] in pixels of the upright screen. With swipe_to this is where the swipe starts.
    tap: Option<[i32; 2]>,
    /// End the touch at [x, y] instead.
    swipe_to: Option<[i32; 2]>,
    /// Text to type into the focused field.
    text: Option<String>,
    /// Key to press: GoHome, GoBack, AppSwitch, Power, AudioVolumeUp, AudioVolumeDown, Enter or Backspace.
    key: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ReadLogs {
    device: String,
    /// Logcat filter, for example "ActivityManager:I *:S". Everything when left out.
    filter: Option<String>,
    /// Newest lines to return, 200 when left out.
    lines: Option<u32>,
}

fn text(result: Result<serde_json::Value>) -> Result<String, String> {
    result.map(|v| v.to_string()).map_err(|e| format!("{e:#}"))
}

impl Server {
    async fn catalog(&self) -> Result<&Catalog> {
        self.catalog.get_or_try_init(|| async { tokio::task::spawn_blocking(Catalog::fetch).await? }).await
    }

    async fn control(&self, device: &str) -> Result<Control> {
        Control::connect(&engine::find(&Store::open()?, device)?).await
    }

    async fn adb(&self, device: &str, args: Vec<String>) -> Result<String> {
        let running = engine::find(&Store::open()?, device)?;
        let out = tokio::task::spawn_blocking(move || {
            engine::adb(&running, &args.iter().map(String::as_str).collect::<Vec<_>>())
        })
        .await??;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

#[tool_router]
impl Server {
    /// List the Android system images Google offers, with size, whether each is installed, and the recommended one.
    #[tool(annotations(read_only_hint = true))]
    async fn list_images(&self, Parameters(p): Parameters<ListImages>) -> Result<String, String> {
        text(
            async {
                let (store, catalog) = (Store::open()?, self.catalog().await?);
                let best = catalog.recommended().map(|b| b.id.clone());
                let images: Vec<_> = catalog
                    .images
                    .iter()
                    .filter(|i| p.all || !i.special)
                    .map(|i| {
                        json!({"image": i.id, "name": i.title(), "detail": i.detail(), "revision": dotted(&i.revision),
                        "size": human(i.size), "installed": store.installed_revision(&i.id).is_some(),
                        "recommended": Some(&i.id) == best.as_ref()})
                    })
                    .collect();
                Ok(json!({"engine_installed": store.installed_revision("emulator"), "images": images}))
            }
            .await,
        )
    }

    /// Download an image in the background, with the emulator engine if it is missing. Ask download_status for the
    /// progress. Calling it again resumes a stopped download. The user must have accepted Google's licence in Forma.
    #[tool]
    async fn download_image(&self, Parameters(p): Parameters<ImageId>) -> Result<String, String> {
        text(
            async {
                self.jobs.start(&Store::open()?, self.catalog().await?, &p.image)?;
                Ok(json!({"started": p.image}))
            }
            .await,
        )
    }

    /// Progress of the downloads that this server started.
    #[tool(annotations(read_only_hint = true))]
    async fn download_status(&self) -> Result<String, String> {
        let list: Vec<_> = self
            .jobs
            .all()
            .into_iter()
            .map(|(id, job)| {
                let p = job.control.snapshot();
                let state = match &*job.result.lock().unwrap() {
                    Some(Ok(())) => "installed".to_string(),
                    Some(Err(e)) => format!("stopped: {e}"),
                    None => match p.phase {
                        Phase::Downloading => "downloading",
                        Phase::Checking => "checking the checksum",
                        Phase::Unpacking => "unpacking",
                    }
                    .into(),
                };
                json!({"image": id, "part": *job.current.lock().unwrap(), "state": state, "done": human(p.done),
                    "total": human(p.total), "percent": p.done * 100 / p.total.max(1),
                    "speed": format!("{}/s", human(p.bytes_per_second as u64))})
            })
            .collect();
        text(Ok(json!(list)))
    }

    /// List the devices of Forma and which of them run, with the adb serial, the layout and whether Android has booted.
    #[tool(annotations(read_only_hint = true))]
    async fn list_devices(&self) -> Result<String, String> {
        text(
            async {
                let devices = Store::open()?.devices();
                let running = engine::running(&devices);
                let mut list = Vec::new();
                for d in devices {
                    let mut entry = json!({"device": d.name, "image": d.image, "running": false});
                    if let Some(r) = running.iter().find(|r| r.name == d.name) {
                        entry["running"] = json!(true);
                        entry["adb_serial"] = json!(r.serial);
                        if let Ok(mut c) = Control::connect(r).await {
                            entry["booted"] = json!(c.booted().await.ok());
                            entry["layout"] = json!(c.layout().await.ok().and_then(|l| LAYOUTS.get(l)).map(|l| l.name));
                        }
                    }
                    list.push(entry);
                }
                Ok(json!(list))
            }
            .await,
        )
    }

    /// Create a device from an installed image. It can switch between phone, foldable, tablet and desktop.
    #[tool]
    async fn create_device(&self, Parameters(p): Parameters<CreateDevice>) -> Result<String, String> {
        text((|| Ok(json!({"created": Store::open()?.create_device(&p.name, &p.image)?.name})))())
    }

    /// Start a device. Returns when the engine answers; ask list_devices until booted is true.
    #[tool]
    async fn start_device(&self, Parameters(p): Parameters<Name>) -> Result<String, String> {
        text(
            async {
                let r = tokio::task::spawn_blocking(move || engine::start(&Store::open()?, &p.device, &[])).await??;
                Ok(json!({"started": r.name, "adb_serial": r.serial}))
            }
            .await,
        )
    }

    /// Stop a running device. Its state is saved, unless the user turned that off in Forma.
    #[tool]
    async fn stop_device(&self, Parameters(p): Parameters<Name>) -> Result<String, String> {
        text(
            async {
                self.control(&p.device).await?.shut_down().await?;
                Ok(json!({"stopping": p.device}))
            }
            .await,
        )
    }

    /// Switch a running device to phone, foldable, tablet or desktop.
    #[tool]
    async fn set_layout(&self, Parameters(p): Parameters<SetLayout>) -> Result<String, String> {
        text(
            async {
                let layout = LAYOUTS
                    .iter()
                    .position(|l| l.name.eq_ignore_ascii_case(&p.layout))
                    .context("Use phone, foldable, tablet or desktop")?;
                self.control(&p.device).await?.set_layout(layout).await?;
                Ok(json!({"layout": LAYOUTS[layout].name}))
            }
            .await,
        )
    }

    /// Install an APK file on a running device.
    #[tool]
    async fn install_apk(&self, Parameters(p): Parameters<InstallApk>) -> Result<String, String> {
        text(self.adb(&p.device, vec!["install".into(), "-r".into(), p.path]).await.map(|o| json!(o.trim())))
    }

    /// Take a screenshot of a running device.
    #[tool(annotations(read_only_hint = true))]
    async fn screenshot(&self, Parameters(p): Parameters<Name>) -> Result<CallToolResult, String> {
        let png = async { self.control(&p.device).await?.screenshot().await }.await.map_err(|e| format!("{e:#}"))?;
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        Ok(CallToolResult::success(vec![ContentBlock::image(data, "image/png")]))
    }

    /// Tap, swipe, type text or press a key on a running device. Give one of them, or several that run in this order.
    #[tool]
    async fn tap_swipe_type(&self, Parameters(p): Parameters<Input>) -> Result<String, String> {
        text(
            async {
                let mut c = self.control(&p.device).await?;
                match (p.tap, p.swipe_to) {
                    (Some([x, y]), Some([x2, y2])) => c.swipe((x, y), (x2, y2)).await?,
                    (Some([x, y]), None) => {
                        c.touch(x, y, true).await?;
                        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                        c.touch(x, y, false).await?;
                    }
                    (None, Some(_)) => anyhow::bail!("swipe_to needs tap as its start"),
                    (None, None) => {}
                }
                if let Some(t) = &p.text {
                    c.text(t).await?;
                }
                if let Some(k) = &p.key {
                    c.key(k).await?;
                }
                Ok(json!("done"))
            }
            .await,
        )
    }

    /// Read the newest lines of logcat from a running device.
    #[tool(annotations(read_only_hint = true))]
    async fn read_logs(&self, Parameters(p): Parameters<ReadLogs>) -> Result<String, String> {
        let filter: Vec<&str> = p.filter.iter().flat_map(|f| f.split_whitespace()).collect();
        if !filter.iter().all(|f| is_log_filter(f)) {
            return Err("A filter looks like `MyApp:D *:S`".into());
        }
        let args = ["logcat", "-d"].into_iter().chain(filter).map(String::from).collect();
        let log = self.adb(&p.device, args).await.map_err(|e| format!("{e:#}"))?;
        // `logcat -t` counts lines before it filters, so the newest lines are taken here.
        let lines: Vec<&str> = log.lines().collect();
        Ok(lines[lines.len().saturating_sub(p.lines.unwrap_or(200) as usize)..].join("\n"))
    }

    /// Ask the user to delete a device with all its data. Nothing is deleted until the user clicks Delete in Forma.
    #[tool]
    async fn delete_device(&self, Parameters(p): Parameters<Name>) -> Result<String, String> {
        text((|| {
            Store::open()?.request_delete(&p.device)?;
            Ok(json!("The user must confirm this in the Forma window"))
        })())
    }
}

#[tool_handler]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("Forma downloads Android system images and runs them as devices on this computer.")
    }
}

#[tokio::main]
pub async fn run() -> Result<()> {
    Server::default().serve(rmcp::transport::stdio()).await?.waiting().await?;
    Ok(())
}

/// The device's shell reads the filter, so only plain `Tag:Level` words may reach it.
fn is_log_filter(word: &str) -> bool {
    !word.starts_with('-') && word.chars().all(|c| c.is_alphanumeric() || "_.:*-".contains(c))
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_filter_takes_only_tags() {
        assert!("MyApp:D *:S com.example.app:V".split(' ').all(super::is_log_filter));
        assert!(!["-c", ";reboot", "$(id)", "a|b"].into_iter().any(super::is_log_filter));
    }
}

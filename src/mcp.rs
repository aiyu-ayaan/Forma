//! MCP server over stdin and stdout. It opens no network port, so only the program that started it can use it.

use crate::catalog::{Catalog, dotted};
use crate::download::{Jobs, Phase, human};
use crate::store::Store;
use anyhow::Result;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{ServerCapabilities, ServerConfig};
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

fn text(result: Result<serde_json::Value>) -> Result<String, String> {
    result.map(|v| v.to_string()).map_err(|e| format!("{e:#}"))
}

impl Server {
    async fn catalog(&self) -> Result<&Catalog> {
        self.catalog.get_or_try_init(|| async { tokio::task::spawn_blocking(Catalog::fetch).await? }).await
    }
}

#[tool_router]
impl Server {
    /// List the Android system images Google offers, with size, whether each is installed, and the recommended one.
    #[tool(annotations(read_only_hint = true))]
    async fn list_images(&self, Parameters(p): Parameters<ListImages>) -> Result<String, String> {
        text(async {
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
        .await)
    }

    /// Download an image in the background, with the emulator engine if it is missing. Ask download_status for the
    /// progress. Calling it again resumes a stopped download. The user must have accepted Google's licence in Forma.
    #[tool]
    async fn download_image(&self, Parameters(p): Parameters<ImageId>) -> Result<String, String> {
        text(async {
            self.jobs.start(&Store::open()?, self.catalog().await?, &p.image)?;
            Ok(json!({"started": p.image}))
        }
        .await)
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

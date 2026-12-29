mod android;
mod app;
mod catalog;
mod chrome;
mod cli;
mod controls;
mod download;
mod engine;
mod mcp;
mod screen;
mod spec;
mod storage;
mod store;
mod tools;
mod ui;
mod update;
mod window;

/// Name of the command and the menu entry of this flavour. Settings and devices are shared.
pub const APP: &str = if cfg!(feature = "dev") { "forma-dev" } else { "forma" };
pub const TITLE: &str = if cfg!(feature = "dev") { "Forma Dev" } else { "Forma" };

fn main() -> anyhow::Result<()> {
    cli::run()
}

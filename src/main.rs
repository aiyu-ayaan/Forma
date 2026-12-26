mod app;
mod catalog;
mod cli;
mod download;
mod engine;
mod mcp;
mod screen;
mod store;
mod window;

fn main() -> anyhow::Result<()> {
    cli::run()
}

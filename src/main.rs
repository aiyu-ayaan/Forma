mod app;
mod catalog;
mod download;
mod engine;
mod mcp;
mod screen;
mod store;

fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("mcp") => mcp::run(),
        Some(other) => anyhow::bail!("Unknown command {other}. Use `forma` or `forma mcp`"),
        None => app::run(),
    }
}

//! VPS Monitor: server resources and Coolify status in the macOS menu bar.

mod alerts;
mod app;
mod config;
mod coolify;
mod meters;
mod metrics;
mod monitor;
mod settings;
mod ssh;

fn main() {
    app::run();
}

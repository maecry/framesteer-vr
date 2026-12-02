#![allow(dead_code)] // the CPU projection and decoder counters are only used by tests

mod app;
mod camera;
mod cli;
mod clock;
mod decode;
mod export;
mod gpu_export;
mod path;
mod probe;
mod project;
mod projection;
mod record;
mod render;
mod sendcmd;
mod settings;
mod timeline;
#[cfg(windows)]
mod update;

pub const APP_NAME: &str = "FrameSteer VR";
pub use app::App;
pub use cli::run as run_cli;

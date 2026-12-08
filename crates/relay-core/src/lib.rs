pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod config;
pub mod doh;
pub mod dpi;
pub mod gametunnel;
pub mod pac;
pub mod pipe;
pub mod platform;
pub mod server;
pub mod service;
pub mod telemetry;
pub mod tunnel;

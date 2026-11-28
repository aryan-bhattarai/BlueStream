//! bluestream application crate: the imperative shell around
//! `bluestream-core`. Pure logic stays in the core (and in small pure helpers
//! here, which are unit-tested); this crate wires up I/O, UI and OS APIs.

pub mod agents;
pub mod api;
pub mod app;
pub mod client;
pub mod config;
pub mod icon;
pub mod log;
pub mod mcp;
pub mod png;
pub mod prompter;
pub mod service;

#[cfg(windows)]
pub mod gui;
#[cfg(windows)]
pub mod win;

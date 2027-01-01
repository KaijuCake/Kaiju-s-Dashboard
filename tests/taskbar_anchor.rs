//! Production anchor math; no real Windows shell/UIAutomation queries.
#![cfg(not(windows))]
#[path = "../src/taskbar_anchor.rs"]
#[allow(dead_code)]
mod taskbar_anchor;

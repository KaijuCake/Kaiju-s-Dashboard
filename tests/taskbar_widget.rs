#![allow(dead_code)]
#[path = "../src/design_tokens.rs"]
mod design_tokens;
#[path = "../src/peripherals.rs"]
mod peripherals;
#[cfg(not(windows))]
#[path = "../src/taskbar_widget.rs"]
mod taskbar_widget;

//! Exercise metadata normalization without enumerating actual host hardware.
//! Windows also runs these in the application's unit test binary.
#![cfg(not(windows))]
#![allow(dead_code)]
#[path = "../src/peripheral_windows.rs"]
mod peripheral_windows;
#[path = "../src/peripherals.rs"]
mod peripherals;

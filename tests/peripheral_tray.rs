//! Pure tests run on non-Windows CI; Windows unit tests in src/main compile
//! the same production module and additionally test actual HICON creation.
#![cfg(not(windows))]
#[path = "../src/peripheral_tray.rs"]
mod peripheral_tray;

// Exercise pure audio percent, opaque ID and endpoint ordering on Linux CI too.
// Windows' main app also includes the module's own unit tests.
#![cfg(not(windows))]
#[path = "../src/audio.rs"]
mod audio;

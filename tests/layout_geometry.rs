// Geometry is platform-independent. Exercise the same production source on a
// non-Windows build host without calling any display or DDC/CI API.
#![cfg(not(windows))]
#![allow(dead_code)]

#[path = "../src/layout_geometry.rs"]
mod layout_geometry;
#[path = "../src/model.rs"]
mod model;

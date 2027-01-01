// Compile and exercise the real deadline gate without invoking native display
// APIs. The same function is called directly before Windows persists a Keep.
#![cfg(not(windows))]
#[path = "../src/layout_confirmation.rs"]
mod layout_confirmation;

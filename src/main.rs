#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod batteryhub;
#[cfg(windows)]
mod commands;
#[cfg(windows)]
mod ddc_controls;
#[cfg(windows)]
mod design_grid;
#[cfg(any(windows, test))]
mod design_tokens;
#[cfg(windows)]
mod display_map;
#[cfg(any(windows, test))]
mod ghub_battery;
#[cfg(windows)]
mod icon;
#[cfg(windows)]
mod layout;
#[cfg(any(windows, test))]
mod logitech_protocol;
#[cfg(windows)]
mod logitech_windows;
#[cfg(windows)]
mod model;
#[cfg(windows)]
mod monitors;
#[cfg(windows)]
mod nav_glyphs;
#[cfg(windows)]
mod peripheral_tray;
#[cfg(windows)]
mod peripheral_windows;
#[cfg(any(windows, test))]
mod peripherals;
#[cfg(windows)]
mod presets;
#[cfg(windows)]
mod profiles;
#[cfg(any(windows, test))]
mod single_instance;
#[cfg(windows)]
mod slider_design;
#[cfg(any(windows, test))]
mod startup;
#[cfg(windows)]
mod taskbar_anchor;
#[cfg(any(windows, test))]
mod taskbar_selection;
#[cfg(windows)]
mod taskbar_widget;
#[cfg(windows)]
mod theme;
#[cfg(any(windows, test))]
mod topology_plan;
#[cfg(windows)]
mod topology_windows;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod worker;

#[cfg(windows)]
fn main() {
    if let Err(error) = run_dashboard() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};

        let text: Vec<u16> = error.encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "Kaiju's Dashboard".encode_utf16().chain([0]).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn run_dashboard() -> Result<(), String> {
    let start_hidden = startup::launch_hidden(std::env::args_os());
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, MB_ICONINFORMATION,
        MB_SETFOREGROUND, MessageBoxW, PostMessageW,
    };

    let name: Vec<u16> = "Local\\KaijuCake.Dashboard"
        .encode_utf16()
        .chain([0])
        .collect();
    // A previous instance may hold its mutex before creating a window or
    // after the tray window is gone. Retry briefly instead of silently
    // discarding an ordinary double-click / relaunch during that interval.
    use single_instance::{Attempt, await_instance};
    let mut copy_notice = None;
    let mutex = await_instance(
        || {
            let mutex = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
            let result = unsafe { GetLastError() };
            if mutex.is_null() {
                return Err(format!(
                    "Could not open the dashboard. Windows error {result}."
                ));
            }
            if result != ERROR_ALREADY_EXISTS {
                return Ok(Attempt::Primary(mutex));
            }
            if start_hidden {
                // A delayed Windows sign-in launch must not interrupt
                // an instance this user already opened.
                unsafe { CloseHandle(mutex) };
                return Ok(Attempt::Forwarded);
            }

            let window = unsafe { FindWindowW(ui::WINDOW_CLASS, ptr::null()) };
            let delivered = if window.is_null() {
                false
            } else {
                let mut process = 0;
                unsafe {
                    if GetWindowThreadProcessId(window, &mut process) != 0 && process != 0 {
                        // Windows may restrict foreground activation; still
                        // request that the existing dashboard restore itself.
                        let _ = AllowSetForegroundWindow(process);
                        let delivered = PostMessageW(window, ui::SHOW_DASHBOARD, 0, 0) != 0;
                        if delivered {
                            let launched = std::env::current_exe()
                                .ok()
                                .and_then(|path| std::fs::canonicalize(path).ok());
                            let running = single_instance::running_executable(process)
                                .and_then(|path| std::fs::canonicalize(path).ok());
                            // A window can disappear or be reassigned while
                            // querying. Do not report a stale PID or path.
                            let mut verified_process = 0;
                            if GetWindowThreadProcessId(window, &mut verified_process) != 0
                                && verified_process == process
                            {
                                copy_notice = single_instance::other_copy_notice(
                                    launched.as_deref(),
                                    running.as_deref(),
                                    env!("CARGO_PKG_VERSION"),
                                );
                            }
                        }
                        delivered
                    } else {
                        false
                    }
                }
            };
            // Release our temporary handle so the former instance can fully
            // exit and the next attempt can become the only running instance.
            unsafe { CloseHandle(mutex) };
            Ok(if delivered {
                Attempt::Forwarded
            } else {
                Attempt::Retry
            })
        },
        || std::thread::sleep(single_instance::RETRY_DELAY),
    )?;
    let Some(mutex) = mutex else {
        // Only a user-initiated launch reaches the path comparison. Hidden
        // sign-in duplicates suppress the notice and do not restore a window.
        if let Some(notice) = copy_notice {
            let text: Vec<u16> = notice.encode_utf16().chain([0]).collect();
            unsafe {
                MessageBoxW(
                    ptr::null_mut(),
                    text.as_ptr(),
                    windows_sys::core::w!("Kaiju's Dashboard"),
                    MB_ICONINFORMATION | MB_SETFOREGROUND,
                );
            }
        }
        return Ok(());
    };
    let outcome = ui::run(start_hidden);
    unsafe { CloseHandle(mutex) };
    outcome
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Kaiju's Dashboard requires Windows.");
}

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod desktop;
#[cfg(any(target_os = "windows", target_os = "macos"))]
mod service;

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn main() -> std::process::ExitCode {
    if desktop::run().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!(
            "Start with --site <isolated loopback origin> --job-root <private directory> [--exporter <official CS2DF>]."
        );
        std::process::ExitCode::from(2)
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn main() -> std::process::ExitCode {
    eprintln!("The desktop candidate targets Windows and macOS.");
    std::process::ExitCode::from(2)
}

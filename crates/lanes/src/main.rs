// GUI subsystem on Windows: no console window for the app. CLI commands attach to the parent
// console instead (see win::attach_parent_console).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod cli;
mod controller;
mod diagnose;
mod download;
#[cfg(any(test, target_os = "macos"))]
mod keymap;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(test, target_os = "macos"))]
mod ndi;
#[cfg(any(windows, target_os = "macos"))]
mod sound;
mod ui;
#[cfg(windows)]
mod win;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = cli::parse(&args);

    #[cfg(windows)]
    {
        win::set_dpi_aware();
        if !matches!(cmd, Ok(cli::Command::Window { .. })) {
            win::attach_parent_console();
        }
    }

    #[cfg(target_os = "macos")]
    mac::stay_responsive();

    let log = if matches!(cmd, Ok(cli::Command::Window { .. })) { "lanes.log" } else { "lanes-cli.log" };
    let _ = lanes_core::logging::init(&lanes_core::store::data_dir().join("logs").join(log));

    match cmd {
        Ok(cli::Command::Window { elevated_relaunch }) => std::process::exit(ui::run(elevated_relaunch)),
        Ok(cmd) => std::process::exit(cli::run(cmd)),
        Err(e) => {
            eprintln!("error: {e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    }
}

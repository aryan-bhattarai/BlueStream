//! `bluestream`: the desktop app (tray + popup) on Windows, or a headless
//! background service with `--headless` (the default on Linux for now).
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    install_panic_log();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "bluestream {}\n\n  bluestream                 start the app (tray icon + panel; Ctrl+Alt+B)\n  bluestream --headless [--mode connect|listen] [--address SPEC] [--name NAME]\n\nUse bluestream-cli to send/read from scripts and agents.",
            env!("CARGO_PKG_VERSION")
        );
        return;
    }
    #[cfg(windows)]
    if !args.iter().any(|a| a == "--headless") {
        bluestream::app::run_gui(&args);
        return;
    }
    bluestream::app::run_headless(&args);
}

/// The desktop app has no console, so panics are appended to
/// `<config dir>/bluestream.log` instead of vanishing.
fn install_panic_log() {
    let log = bluestream::config::config_dir().join("bluestream.log");
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let line = format!(
            "[{}] panic in thread '{thread}': {info}
{backtrace}
",
            bluestream::service::now().0
        );
        let _ = std::fs::create_dir_all(log.parent().unwrap_or(std::path::Path::new(".")));
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
        default(info);
    }));
}

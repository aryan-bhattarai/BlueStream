//! "Start with Windows" via the per-user Run key (no admin rights needed).

use std::os::windows::process::CommandExt;
use std::process::Command;

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "bluestream";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn reg(args: &[&str]) -> bool {
    Command::new("reg")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn is_enabled() -> bool {
    reg(&["query", RUN_KEY, "/v", VALUE])
}

pub fn set(enabled: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let ok = if enabled {
        reg(&[
            "add",
            RUN_KEY,
            "/v",
            VALUE,
            "/t",
            "REG_SZ",
            "/d",
            &format!("\"{}\" --background", exe.display()),
            "/f",
        ])
    } else {
        reg(&["delete", RUN_KEY, "/v", VALUE, "/f"])
    };
    ok.then_some(())
        .ok_or_else(|| "could not update the Windows Run key".into())
}

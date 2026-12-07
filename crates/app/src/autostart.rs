//! Windows: starting the app when the user signs in, which is a line for
//! it among those the registry keeps for this user. It starts with
//! [`ARGUMENT`], for the tray item alone.

use std::os::windows::process::CommandExt as _;
use std::process::Command;

use rbw_desktop_core::APP_NAME;

/// Asks for no window at the start.
pub const ARGUMENT: &str = "--background";

const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

fn reg(action: &str) -> Command {
    let mut reg = Command::new("reg");
    reg.args([action, RUN, "/v", APP_NAME])
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    reg
}

pub fn enabled() -> bool {
    reg("query")
        .output()
        .is_ok_and(|output| output.status.success())
}

pub fn set(on: bool) -> std::io::Result<()> {
    let mut reg = reg(if on { "add" } else { "delete" });
    if on {
        let app = std::env::current_exe()?;
        reg.args(["/t", "REG_SZ", "/d"])
            .arg(format!("\"{}\" {ARGUMENT}", app.display()));
    }
    let status = reg.arg("/f").status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("reg: {status}")))
    }
}

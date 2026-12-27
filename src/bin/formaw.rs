//! Opens the Forma window on Windows without a console window beside it. The Start menu runs this program, while
//! `forma.exe` stays a normal command for terminals.
#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let forma = std::env::current_exe()?.with_file_name("forma.exe");
    std::process::Command::new(forma).arg("app").creation_flags(CREATE_NO_WINDOW).spawn()?;
    Ok(())
}

#[cfg(not(windows))]
fn main() {}

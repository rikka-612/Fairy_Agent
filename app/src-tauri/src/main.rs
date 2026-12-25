// Prevents additional console window on Windows, DO NOT REMOVE!!
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() -> std::io::Result<()> {
    #[cfg(windows)]
    if !unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool() {
        return start_as_admin();
    }
    app_lib::run();
    Ok(())
}

// Request UAC before Tauri takes the single-instance lock or starts desktop input.
#[cfg(windows)]
fn start_as_admin() -> std::io::Result<()> {
    use windows::Win32::UI::Shell::{
        PathGetArgsW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};

    unsafe extern "system" {
        fn GetCommandLineW() -> PCWSTR;
    }
    let exe = HSTRING::from(std::env::current_exe()?.as_path());
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: unsafe { PCWSTR(PathGetArgsW(GetCommandLineW()).0) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut launch) }.map_err(Into::into)
}

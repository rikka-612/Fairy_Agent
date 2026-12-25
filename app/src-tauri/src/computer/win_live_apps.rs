//! Resolve Live requests to a real GUI application. Window titles are data,
//! never executable names or command lines.
use super::*;
use std::path::{Path, PathBuf};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::PCWSTR;

fn executable(app: &str) -> String {
    let lower = exe_stem(app).to_lowercase();
    let stem = match super::super::norm_app(&lower).as_str() {
        "microsoftword" | "word" => "winword",
        "microsoftexcel" => "excel",
        "microsoftpowerpoint" | "powerpoint" => "powerpnt",
        "adobeillustrator" => "illustrator",
        "adobephotoshop" => "photoshop",
        "solidworks" => "sldworks",
        "calculator" | "计算器" => "calc",
        "paint" | "画图" => "mspaint",
        _ => alias(&lower),
    };
    format!("{stem}.exe")
}

fn matches_exe(expected: &str, actual: &str) -> bool {
    actual.eq_ignore_ascii_case(expected)
        || matches!(
            (expected, actual.to_ascii_lowercase().as_str()),
            ("calc.exe", "calculator.exe" | "calculatorapp.exe")
                | ("mspaint.exe", "paintapp.exe")
                | ("wechat.exe", "weixin.exe")
        )
}

fn app_id(pid: u32) -> Option<String> {
    let mut id = [0u16; 256];
    let mut len = id.len() as u32;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let status = GetApplicationUserModelId(process, &mut len, id.as_mut_ptr());
        let _ = CloseHandle(process);
        (status == 0).then(|| String::from_utf16_lossy(&id[..len as usize - 1]))
    }
}

fn app_window(w: &EnumEntry) -> Option<WindowTarget> {
    if super::super::browser_route::brand(&w.exe).is_some() { return None; }
    let hwnd = HWND(w.hwnd as *mut _);
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    // Explorer also owns the desktop and taskbar, even with no folders open.
    if (w.exe.eq_ignore_ascii_case("explorer.exe") && !matches!(class.as_str(), "CabinetWClass" | "ExploreWClass"))
        || class.to_ascii_lowercase().contains("splash")
        || unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok()
    {
        return None;
    }
    checked_pin(i64::from(w.pid), w.hwnd as i64)
}

pub(in crate::computer) fn live_target(app: &str) -> Option<WindowTarget> {
    let exe = executable(app);
    enum_visible_windows().into_iter().filter(|w| {
        matches_exe(&exe, &w.exe) || app_id(content_pid(HWND(w.hwnd as *mut _), w.pid))
            .is_some_and(|id| id.eq_ignore_ascii_case(app))
    }).find_map(|w| app_window(&w))
}

pub(in crate::computer) fn live_app_windows() -> Vec<(WindowTarget, String, String)> {
    enum_visible_windows().into_iter().filter_map(|w| {
        Some((app_window(&w)?, w.exe, w.title))
    }).collect()
}

fn registered(exe: &str) -> Option<PathBuf> {
    let key = wide(&format!(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}"
    ));
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .find_map(|root| {
            let mut buf = [0u16; 4096];
            let mut bytes = std::mem::size_of_val(&buf) as u32;
            unsafe {
                RegGetValueW(
                    root,
                    PCWSTR(key.as_ptr()),
                    PCWSTR::null(),
                    RRF_RT_REG_SZ,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut bytes),
                )
                .ok()
                .ok()?;
            }
            let raw = String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0)?]);
            let path = PathBuf::from(raw.trim().trim_matches('"'));
            valid_program(&path).then_some(path)
        })
}

fn valid_program(path: &Path) -> bool {
    check_program(path).unwrap_or(false)
}

fn check_program(path: &Path) -> std::io::Result<bool> {
    Ok(path.is_absolute()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        && path.metadata()?.is_file())
}

// AppsFolder covers both Start menu shortcuts and packaged applications.
fn start_menu(app: &str) -> Result<PathBuf, String> {
    use windows::Win32::System::Variant::VariantToString;
    use windows::Win32::UI::Shell::{FolderItem2, IShellDispatch, Shell};

    let name = super::super::norm_app(app);
    let mut found = Vec::new();
    let mut missing = None;
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let result = (|| -> windows::core::Result<()> {
        unsafe {
            let shell: IShellDispatch = CoCreateInstance(&Shell, None, CLSCTX_INPROC_SERVER)?;
            let apps = shell.NameSpace(&"shell:AppsFolder".into())?.Items()?;
            for i in 0..apps.Count()? {
                let item = apps.Item(&i.into())?;
                let id = item.Path()?.to_string();
                if !id.eq_ignore_ascii_case(app) && super::super::norm_app(&item.Name()?.to_string()) != name {
                    continue;
                }
                let target = item.cast::<FolderItem2>()?
                    .ExtendedProperty(&"System.Link.TargetParsingPath".into())?;
                let mut path = [0u16; 4096];
                VariantToString(&target, &mut path)?;
                let path = PathBuf::from(PCWSTR(path.as_ptr()).to_string()?);
                match check_program(&path) {
                    Ok(true) => found.push(path),
                    Ok(false) if path.as_os_str().is_empty() && !id.is_empty() => {
                        found.push(PathBuf::from(format!(r"shell:AppsFolder\{id}")));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing = Some(path),
                    _ => {}
                }
            }
        }
        Ok(())
    })();
    if init.is_ok() {
        unsafe { CoUninitialize() };
    }
    result.map_err(|e| e.to_string())?;
    found.sort();
    found.dedup();
    match found.len() {
        0 => Err(match missing {
            Some(path) => format!("找到「{app}」的快捷方式，但目标文件 {} 不存在。", path.display()),
            None => format!("未找到「{app}」的可用启动入口。"),
        }),
        1 => Ok(found.pop().unwrap()),
        _ => Err(format!("找到多个名为「{app}」的程序。")),
    }
}

pub(in crate::computer) fn live_program(app: &str) -> Result<(String, String), String> {
    let exe = match super::super::live_window::browser_name(app) {
        Some("Chrome") => "chrome.exe".to_string(),
        Some("Edge") => "msedge.exe".to_string(),
        _ => executable(app),
    };
    let windows = std::env::var_os("SystemRoot").map(PathBuf::from);
    let installed = || registered(&exe)
        .or_else(|| {
            windows
                .as_ref()
                .map(|d| d.join("System32").join(&exe))
                .filter(|p| valid_program(p))
        })
        .or_else(|| windows.map(|d| d.join(&exe)).filter(|p| valid_program(p)))
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|d| PathBuf::from(d).join(r"Microsoft\WindowsApps").join(&exe))
                .filter(|p| valid_program(p))
        });
    // Some Windows-generated Start IDs contain a directory separator.
    let path = match (!app.contains('\\')).then(installed).flatten() {
        Some(path) => path,
        None => start_menu(app)?,
    };
    let identity = path.file_name().and_then(|s| s.to_str()).ok_or("无法识别应用程序名")?;
    if super::super::live_window::browser_name(identity)
        != super::super::live_window::browser_name(app)
    {
        return Err("程序与指定的浏览器不匹配。".into());
    }
    Ok((path.to_string_lossy().into_owned(), identity.to_owned()))
}

pub(in crate::computer) fn launch_live(program: &str, url: Option<&reqwest::Url>) -> Result<(), String> {
    let arg = url.map(|u| format!("\"{}\"", u.as_str().replace('"', "%22")));
    shell_open(program, arg.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_and_launch_share_executable_identity() {
        for (name, actual) in [
            ("Word", "WINWORD.EXE"),
            ("Microsoft PowerPoint", "POWERPNT.EXE"),
            ("计算器", "CalculatorApp.exe"),
            ("文件资源管理器", "explorer.exe"),
            ("记事本", "notepad.exe"),
            ("Acme Studio", "Acme Studio.exe"),
        ] {
            assert!(matches_exe(&executable(name), actual));
        }
        assert!(!matches_exe("word.exe", "wordpad.exe"));
        assert!(!matches_exe("msedge.exe", "msedgewebview2.exe"));
    }
}

//! Resolve Live requests to a real GUI application. Never run a command line,
//! search the working directory, or use document/webpage titles as app names.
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

pub(in crate::computer) fn live_target(app: &str) -> Option<WindowTarget> {
    let exe = executable(app);
    enum_visible_windows().into_iter().find_map(|w| {
        if !matches_exe(&exe, &w.exe) || super::super::browser_route::brand(&w.exe).is_some() {
            return None;
        }
        let hwnd = HWND(w.hwnd as *mut _);
        let mut class = [0u16; 128];
        let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        // Explorer also owns the desktop and taskbar, even with no folders open.
        if (exe == "explorer.exe" && !matches!(class.as_str(), "CabinetWClass" | "ExploreWClass"))
            || class.to_ascii_lowercase().contains("splash")
            || unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok()
        {
            return None;
        }
        checked_pin(i64::from(w.pid), w.hwnd as i64)
    })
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
    path.is_absolute()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        && path.is_file()
}

// Match the installed display name, then read its actual executable. Neither
// shortcut arguments nor document associations are passed to the launcher.
fn shortcuts(dir: &Path, name: &str, depth: u8, hits: &mut Vec<PathBuf>) {
    let Ok(entries) = dir.read_dir() else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() && depth > 0 {
            shortcuts(&path, name, depth - 1, hits);
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("lnk"))
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| super::super::norm_app(s) == name)
        {
            hits.push(path);
        }
    }
}

fn shortcut_program(path: &Path) -> Option<PathBuf> {
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(PCWSTR(wide(path.to_str()?).as_ptr()), STGM_READ)
            .ok()?;
        let mut buf = [0u16; 4096];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let exe = PathBuf::from(String::from_utf16_lossy(
            &buf[..buf.iter().position(|c| *c == 0)?],
        ));
        valid_program(&exe).then_some(exe)
    }
}

fn start_menu(app: &str) -> Result<Option<PathBuf>, String> {
    let mut links = Vec::new();
    let name = super::super::norm_app(app);
    for dir in ["APPDATA", "ProgramData"]
        .into_iter()
        .filter_map(std::env::var_os)
    {
        let root = PathBuf::from(dir).join(r"Microsoft\Windows\Start Menu\Programs");
        shortcuts(&root, &name, 4, &mut links);
    }
    if links.is_empty() {
        return Ok(None);
    }
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut paths: Vec<_> = links
        .iter()
        .filter_map(|path| shortcut_program(path))
        .collect();
    if init.is_ok() {
        unsafe { CoUninitialize() };
    }
    paths.sort();
    paths.dedup();
    if paths.len() > 1 {
        return Err(format!("找到多个名为「{app}」的程序，请指定要使用的版本。"));
    }
    Ok(paths.pop())
}

pub(in crate::computer) fn live_program(app: &str) -> Result<(String, String), String> {
    let exe = match super::super::live_window::browser_name(app) {
        Some("Chrome") => "chrome.exe".to_string(),
        Some("Edge") => "msedge.exe".to_string(),
        _ => executable(app),
    };
    let windows = std::env::var_os("SystemRoot").map(PathBuf::from);
    let installed = registered(&exe)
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
    let path = match installed {
        Some(p) => p,
        None => start_menu(app)?
            .ok_or_else(|| format!("未找到已安装的「{app}」，请告诉我开始菜单里的应用名称。"))?,
    };
    let identity = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("无法识别应用程序名")?;
    if super::super::live_window::browser_name(identity)
        != super::super::live_window::browser_name(app)
    {
        return Err("程序与指定的浏览器不匹配。".into());
    }
    Ok((
        path.to_str().ok_or("无法识别应用路径")?.to_owned(),
        identity.to_owned(),
    ))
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

//! "Why is my computer slow?": battery, disks, memory, CPU and the busiest programs,
//! network and uptime, read with the system's own tools.

#[cfg(target_os = "macos")]
use super::output_with_timeout;
use std::time::Duration;

#[cfg(target_os = "macos")]
fn run(program: &str, args: &[&str]) -> String {
    let mut c = std::process::Command::new(program);
    c.args(args);
    output_with_timeout(c, Duration::from_secs(10)).map(|o| String::from_utf8_lossy(&o).trim().to_string()).unwrap_or_default()
}

#[cfg(target_os = "macos")]
pub fn status() -> Result<String, String> {
    let mut out = String::new();
    let batt = run("/usr/bin/pmset", &["-g", "batt"]);
    let batt = batt.lines().skip(1).collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
    out += &format!("电池：{}\n", if batt.is_empty() { "没有电池（台式机）".into() } else { batt });
    let therm = run("/usr/bin/pmset", &["-g", "therm"]);
    if therm.contains("CPU_Speed_Limit") && !therm.contains("CPU_Speed_Limit \t= 100") && !therm.contains("CPU_Speed_Limit = 100") {
        out += &format!("温度降频：{}\n", therm.lines().filter(|l| l.contains("Limit")).collect::<Vec<_>>().join("；"));
    }
    let df = run("/bin/df", &["-h", "/System/Volumes/Data"]);
    if let Some(l) = df.lines().nth(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() >= 5 {
            out += &format!("磁盘：共 {}，已用 {}（{}），剩余 {}\n", f[1], f[2], f[4], f[3]);
        }
    }
    let mem_total = run("/usr/sbin/sysctl", &["-n", "hw.memsize"]).parse::<f64>().unwrap_or(0.0) / 1073741824.0;
    let pressure = run("/usr/bin/memory_pressure", &["-Q"]);
    let free = pressure.lines().find(|l| l.contains("percentage")).and_then(|l| l.rsplit(':').next()).unwrap_or("").trim().to_string();
    out += &format!("内存：共 {mem_total:.0} GB，空闲比例 {free}\n");
    let swap = run("/usr/sbin/sysctl", &["-n", "vm.swapusage"]);
    if !swap.is_empty() {
        out += &format!("交换空间：{swap}\n");
    }
    out += &format!("负载（1/5/15 分钟）：{}，CPU 核数 {}\n", run("/usr/sbin/sysctl", &["-n", "vm.loadavg"]).trim_matches(|c| c == '{' || c == '}' || c == ' '), run("/usr/sbin/sysctl", &["-n", "hw.ncpu"]));
    // Two samples a second apart: the first one's CPU figures are since boot.
    let top = run("/usr/bin/top", &["-l", "2", "-s", "1", "-o", "cpu", "-n", "8", "-stats", "pid,command,cpu,mem,power"]);
    if let Some(i) = top.rfind("PID") {
        out += "占用最高的程序（CPU% / 内存 / 耗电指数）：\n";
        for l in top[i..].lines().skip(1).filter(|l| !l.trim().is_empty()).take(8) {
            out += &format!("  {}\n", l.split_whitespace().collect::<Vec<_>>().join("  "));
        }
    }
    let iface = run("/sbin/route", &["-n", "get", "default"]).lines().find(|l| l.trim_start().starts_with("interface:")).map(|l| l.trim().replace("interface: ", "")).unwrap_or_default();
    let wifi = run("/usr/sbin/networksetup", &["-getairportnetwork", "en0"]);
    out += &format!("网络：{}{}\n", if iface.is_empty() { "没有默认网络连接".into() } else { format!("经由 {iface}") }, if wifi.contains(':') { format!("，{wifi}") } else { String::new() });
    out += &format!("开机时长：{}\n", run("/usr/bin/uptime", &[]).split(',').next().unwrap_or("").trim());
    Ok(out)
}

#[cfg(windows)]
pub fn status() -> Result<String, String> {
    let script = r#"
$b = Get-CimInstance Win32_Battery -ErrorAction SilentlyContinue
if ($b) { "电池：{0}%，{1}" -f $b.EstimatedChargeRemaining, $(if ($b.BatteryStatus -eq 2) { '接着电源' } else { '用电池' }) } else { '电池：没有电池（台式机）' }
Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3' | ForEach-Object { '磁盘 {0}：共 {1:N0} GB，剩余 {2:N1} GB' -f $_.DeviceID, ($_.Size/1GB), ($_.FreeSpace/1GB) }
$os = Get-CimInstance Win32_OperatingSystem
'内存：共 {0:N1} GB，可用 {1:N1} GB' -f ($os.TotalVisibleMemorySize/1MB), ($os.FreePhysicalMemory/1MB)
'CPU 总占用：{0}%' -f (Get-CimInstance Win32_Processor | Measure-Object LoadPercentage -Average).Average
$n = [Environment]::ProcessorCount
'占用最高的程序（CPU% / 内存）：'
Get-CimInstance Win32_PerfFormattedData_PerfProc_Process | Where-Object { $_.Name -notin '_Total','Idle' } | Sort-Object PercentProcessorTime -Descending | Select-Object -First 8 | ForEach-Object { '  {0}  {1:N0}%  {2:N0} MB' -f $_.Name, ($_.PercentProcessorTime / $n), ($_.WorkingSetPrivate/1MB) }
$w = netsh wlan show interfaces 2>$null | Select-String '^\s+(SSID|Signal|信号|State|状态)\s' | ForEach-Object { $_.Line.Trim() -replace '\s+:\s+', ': ' }
'网络：' + $(if ($w) { $w -join '；' } else { (Get-NetConnectionProfile -ErrorAction SilentlyContinue | ForEach-Object { $_.InterfaceAlias + ' ' + $_.IPv4Connectivity }) -join '；' })
'开机时长：{0:%d} 天 {0:hh} 小时' -f ((Get-Date) - $os.LastBootUpTime)
"#;
    super::powershell(script, &[], Duration::from_secs(30))
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn status() -> Result<String, String> {
    Err("当前平台不支持".into())
}

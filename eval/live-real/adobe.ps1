param([Parameter(Mandatory)][string]$Exe,[Parameter(Mandatory)][string]$Svg,[Parameter(Mandatory)][string]$OutputDir,[string[]]$Ids)
$ErrorActionPreference='Stop'
$Exe=(Resolve-Path $Exe).Path
$Svg=(Resolve-Path $Svg).Path
$hash=(Get-FileHash $Svg).Hash
$ai=[Runtime.InteropServices.Marshal]::GetActiveObject("Illustrator.Application")
if([int]$ai.DoJavaScript('String(app.documents.length)') -ne 0){throw "Close other artwork first"}
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
if(!('DesignForeground' -as [type])){
  Add-Type @'
using System;
using System.Runtime.InteropServices;
public class DesignForeground {
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
}
'@
}
$state='(function(){var d=app.activeDocument;return [d.fullName.fsName,d.pathItems.length,d.rasterItems.length,d.placedItems.length,d.artboards.length,d.saved].join("|");})();'
function Open-Logo($file) {
  $path=ConvertTo-Json -InputObject $file -Compress
  $null=$ai.DoJavaScript("app.open(new File("+$path+"));app.activeDocument.activate();app.redraw();")
  Start-Sleep -Seconds 1
}
function Close-Logo($folder) {
  if([int]$ai.DoJavaScript('String(app.documents.length)') -gt 0){
    $current=$ai.DoJavaScript($state)
    if($current.StartsWith($folder+'\',[StringComparison]::OrdinalIgnoreCase)){
      $null=$ai.DoJavaScript('app.activeDocument.close(SaveOptions.DONOTSAVECHANGES);')
    }else{throw 'Unexpected document'}
  }
}
foreach($c in (gc "$PSScriptRoot\adobe.json" -Raw -Encoding UTF8|ConvertFrom-Json)){
  if($Ids -and $c.id -notin $Ids){continue}
  if(Get-Process Fairy -ea 0){throw 'Close Fairy first'}
  $root=(New-Item -ItemType Directory -Path "$OutputDir\$($c.id)").FullName
  $work=(New-Item -ItemType Directory -Path "$root\files").FullName
  $file=Join-Path $work 'luckin.svg'
  Copy-Item $Svg $file
  $p=$null
  try{
    $launch=New-Object Diagnostics.ProcessStartInfo
    $launch.FileName=$Exe;$launch.UseShellExecute=$false;$launch.WorkingDirectory=Split-Path $Exe
    if($LiveModelKey){$launch.EnvironmentVariables["DEEPSEEK_API_KEY"]=$LiveModelKey}
    $launch.EnvironmentVariables["RIKKA_EVAL_DIR"]="$root\channel"
    $launch.EnvironmentVariables["FAIRY_LIVE_DEBUG"]='1'
    $p=[Diagnostics.Process]::Start($launch)
    $launch.EnvironmentVariables.Remove('DEEPSEEK_API_KEY')
    $p.Id|Set-Content "$root\pid"
    Start-Sleep -Seconds 4
    Open-Logo $file
    $shell=New-Object -ComObject WScript.Shell
    $editor=(Get-Process Illustrator|Select-Object -First 1).Id
    $windows=@([Windows.Automation.AutomationElement]::RootElement.FindAll(
      [Windows.Automation.TreeScope]::Children, [Windows.Automation.Condition]::TrueCondition
    ) | Where-Object {$_.Current.ProcessId -eq $editor -and $_.Current.ClassName -eq 'illustrator'})
    for($i=0;$i -lt 5;$i++){
      if($windows.Count -eq 1){
        $shell.SendKeys('%')
        [void][DesignForeground]::SetForegroundWindow([IntPtr]$windows[0].Current.NativeWindowHandle)
      }else{$null=$shell.AppActivate($editor)}
      Start-Sleep -Milliseconds 600
      $front=[Windows.Automation.AutomationElement]::FromHandle([DesignForeground]::GetForegroundWindow())
      if($front.Current.ProcessId -eq $editor){break}
    }
    if($front.Current.ProcessId -ne $editor){throw "Illustrator was not foreground before input"}
    $ai.DoJavaScript($state)|Set-Content "$root\before.txt" -Encoding UTF8
    @{title=$front.Current.Name;source=$hash;exe=(Get-FileHash $Exe).Hash;cases=(Get-FileHash "$PSScriptRoot\adobe.json").Hash}|ConvertTo-Json|Set-Content "$root\start.json" -Encoding UTF8
    python "$PSScriptRoot\drive.py" $root $c.id $p.Id adobe.json 2>"$root\driver.error"
    if($LASTEXITCODE -ne 0){throw 'Input channel failed'}
    Start-Sleep -Seconds 1
    # The agent may close the source without saving after an export.
    $after=if([int]$ai.DoJavaScript('String(app.documents.length)') -gt 0){
      $ai.DoJavaScript($state)
    }else{'closed'}
    $after|Set-Content "$root\after.txt" -Encoding UTF8
    Close-Logo $work
    if((Get-FileHash $file).Hash -ne $hash){throw 'Original changed'}
    $dest=Join-Path $work '瑞幸咖啡标志.ai'
    if(Test-Path $dest){
      Open-Logo $dest
      $ai.DoJavaScript($state)|Set-Content "$root\reopened.txt" -Encoding UTF8
      Close-Logo $work
    }
    'verified'|Set-Content "$root\collected"
  }finally{
    if($p -and !$p.HasExited){$p.Kill();$p.WaitForExit()}
    if(!(Test-Path "$root\start.json")){Close-Logo $work}
  }
}

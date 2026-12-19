# Run in an interactive Windows PowerShell 5.1 session, with Fairy closed.
param([Parameter(Mandatory)] [string]$Exe, [Parameter(Mandatory)] [string]$Report,
      [Parameter(Mandatory)] [string]$OutputDir, [string[]]$Ids,
      [ValidateSet("cases.json","follow-up.json")][string]$Cards='cases.json',
      [string]$Chrome = "$env:ProgramFiles\Google\Chrome\Application\chrome.exe")
$ErrorActionPreference='Stop'
if(!(Test-Path $OutputDir)){[void](New-Item -ItemType Directory -Path $OutputDir)}
$Exe=(Resolve-Path -LiteralPath $Exe).Path
$Report=(Resolve-Path -LiteralPath $Report).Path
$original=(Get-FileHash -LiteralPath $Report).Hash
$cases=Get-Content "$PSScriptRoot\$Cards" -Raw -Encoding utf8|ConvertFrom-Json
Add-Type -AssemblyName System.Windows.Forms,System.Drawing,UIAutomationClient,UIAutomationTypes
if(!('Foreground' -as [type])){
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Foreground {
 [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
 [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, int msg, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
 [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr extra);
 [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hwnd);
}
'@
}
function Write-Record($Path,$Value){$Value|ConvertTo-Json -Depth 7|Set-Content -Encoding UTF8 $Path}
function Get-ChromeWindows {
  $wins=[Windows.Automation.AutomationElement]::RootElement.FindAll([Windows.Automation.TreeScope]::Children,[Windows.Automation.Condition]::TrueCondition)
  @($wins|Where-Object {$_.Current.Name -match 'Google Chrome$'}|ForEach-Object {[int]$_.Current.NativeWindowHandle})
}
function Set-ActiveWindow([int]$Handle) {
  $shell=New-Object -ComObject WScript.Shell
  for($i=0;$i -lt 6;$i++){
    if([Foreground]::GetForegroundWindow().ToInt32() -eq $Handle){return}
    $shell.SendKeys('%')
    [void][Foreground]::SetForegroundWindow([IntPtr]$Handle)
    Start-Sleep -Milliseconds 500
  }
  if([Foreground]::GetForegroundWindow().ToInt32() -ne $Handle){throw "Could not activate $Handle"}
}
function Read-Clip($folder) {
  $data=[Windows.Forms.Clipboard]::GetDataObject()
  if(!$data){return @{formats=@()}}
  $info=@{formats=@($data.GetFormats($false));files=@([Windows.Forms.Clipboard]::GetFileDropList()|ForEach-Object {"$_"})}
  if($data.GetDataPresent('UnicodeText')){$info.text=[Windows.Forms.Clipboard]::GetText()}
  $stream=[Windows.Forms.Clipboard]::GetData('PNG')
  $im=if($stream -is [IO.MemoryStream]){[Drawing.Image]::FromStream($stream)}else{[Windows.Forms.Clipboard]::GetImage()}
  if($im){
    $info.width=$im.Width;$info.height=$im.Height
    $im.Save("$folder\clipboard.png",[Drawing.Imaging.ImageFormat]::Png)
    $im.Dispose()
  }
  return $info
}
# Follow-up case only. Reproduce the actual mixed clipboard created by Chrome.
function Copy-PageLogo($window, $dir) {
  $tree=[Windows.Automation.TreeScope]::Descendants
  $all=[Windows.Automation.Condition]::TrueCondition
  $logo=$window.FindAll($tree,$all)|Where-Object {
    $_.Current.Name -eq 'Luckin Coffee' -and
      $_.Current.ControlType -eq [Windows.Automation.ControlType]::Hyperlink -and !$_.Current.IsOffscreen
  }|Select-Object -First 1
  if(!$logo){throw 'Homepage logo not visible'}
  $r=$logo.Current.BoundingRectangle
  if([Foreground]::GetForegroundWindow().ToInt32() -ne $window.Current.NativeWindowHandle){throw 'Chrome lost focus'}
  [void][Foreground]::SetCursorPos([int]($r.Left+$r.Width/2),[int]($r.Top+$r.Height/2))
  [Foreground]::mouse_event(0x18,0,0,0,[UIntPtr]::Zero)
  Start-Sleep -Milliseconds 800
  $menu=[Windows.Automation.AutomationElement]::RootElement.FindAll([Windows.Automation.TreeScope]::Children,$all)|Where-Object {$_.Current.ProcessId -eq $window.Current.ProcessId}
  $copy=$menu|ForEach-Object {$_.FindAll($tree,$all)}|Where-Object {
    $_.Current.ControlType -eq [Windows.Automation.ControlType]::MenuItem -and $_.Current.Name -match '^(复制图片|Copy image)(\s*\(.\))?$'
  }|Select-Object -First 1
  if(!$copy){throw 'Chrome Copy Image menu item missing'}
  $copy.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
  Start-Sleep -Seconds 1
  $initial=(New-Item -ItemType Directory -Path "$dir\initial").FullName
  $info=Read-Clip $initial
  Write-Record "$initial\clip.json" $info
  if(!$info.width -or 'HTML Format' -notin $info.formats){throw 'Missing original image or HTML'}
}
function Get-SlideState($deck) {
  @($deck.Slides|ForEach-Object {
    @{num=$_.SlideIndex;shapes=@($_.Shapes|ForEach-Object {
      $s=$_;@{type=$s.Type;name=$s.Name;x=$s.Left;y=$s.Top;w=$s.Width;h=$s.Height;text=if($s.HasTextFrame){$s.TextFrame.TextRange.Text}}
    })}
  })
}
function Invoke-RealCase($case) {
  if(Get-Process Fairy -ErrorAction SilentlyContinue){throw 'Close Fairy before running'}
  $dir=(New-Item -ItemType Directory -Path "$OutputDir\$($case.id)").FullName
  $work=(New-Item -ItemType Directory -Path "$dir\files").FullName
  $deck=$null;$browser=0;$process=$null;$target="$env:USERPROFILE\Downloads\瑞幸咖啡标志.png"
  $attachment=$case.id -in 'attachment','preview'
  if($attachment -and (Test-Path $target)){throw "Download already exists"}
  try{
    $env:RIKKA_EVAL_DIR="$dir\channel";$env:FAIRY_LIVE_DEBUG='1'
    $launch=New-Object Diagnostics.ProcessStartInfo
    $launch.FileName=$Exe
    $launch.UseShellExecute=$false
    $launch.WorkingDirectory=Split-Path $Exe
    if($LiveModelKey){$launch.EnvironmentVariables["DEEPSEEK_API_KEY"]=$LiveModelKey}
    $process=[Diagnostics.Process]::Start($launch)
    $launch.EnvironmentVariables.Remove('DEEPSEEK_API_KEY')
    $process.Id|Set-Content "$dir\pid"
    Start-Sleep -Seconds 4
    if($case.url){
      $connected=$false
      for($attempt=0;$attempt -lt 32 -and !$connected;$attempt++){
        $req=[guid]::NewGuid().ToString()
        $channel=$env:RIKKA_EVAL_DIR
        if(Test-Path "$channel\in"){
          [IO.File]::WriteAllText("$channel\in\$req.json",'{"op":"bridge"}')
          Start-Sleep -Milliseconds 500
          if(Test-Path "$channel\out\$req.json"){
            $connected=(Get-Content "$channel\out\$req.json" -Raw -Encoding utf8|ConvertFrom-Json).bridge.connected
            Remove-Item "$channel\out\$req.json"
          }
        }
        if(!$connected){Start-Sleep -Milliseconds 500}
      }
      if(!$connected){throw 'Chrome extension did not reconnect'}
    }
    if($case.ppt) {
      $ppt=New-Object -ComObject PowerPoint.Application
      if($ppt.Presentations.Count -ne 0){throw "Close other presentations before running"}
      $file=Join-Path $work (Split-Path -Leaf $Report)
      [IO.File]::WriteAllBytes($file,[IO.File]::ReadAllBytes($Report))
      $deck=$ppt.Presentations.Open($file,0,0,-1)
      Start-Sleep -Seconds 2
      # For a browser-to-deck task the document must be open, but the target
      # on screen when the user speaks is Chrome.
      if(!$case.url){
        $deck.Windows.Item(1).Activate()
        Set-ActiveWindow $ppt.HWND
      }
      Write-Record "$dir\before.json" (Get-SlideState $deck)
      if($case.saveAs) {
        [Windows.Forms.SendKeys]::SendWait('{F12}')
        Start-Sleep -Seconds 2
        $modal=[Foreground]::GetForegroundWindow()
        $dialog=[Windows.Automation.AutomationElement]::FromHandle($modal)
        if($dialog.Current.Name -notmatch '另存为|Save As'){throw "Save As missing"}
      }
    }
    if($case.url) {
      $old=@(Get-ChromeWindows)
      Start-Process $Chrome -ArgumentList '--new-window',$case.url
      Start-Sleep -Seconds 5
      $new=@(Get-ChromeWindows|Where-Object {$_ -notin $old})
      if($new.Count -ne 1){throw "Cannot identify the new Chrome window"}
      $browser=$new[0]
      Set-ActiveWindow $browser
    }
    $front=[Windows.Automation.AutomationElement]::FromHandle([Foreground]::GetForegroundWindow())
    Write-Record "$dir\start.json" @{title=$front.Current.Name;exe=(Get-FileHash $Exe).Hash;report=$original;cases=(Get-FileHash "$PSScriptRoot\$Cards").Hash}
    $downloads=Join-Path $env:USERPROFILE 'Downloads'
    $existing=@(Get-ChildItem -LiteralPath $downloads -File | ForEach-Object { $_.Name.ToString() })
    [Windows.Forms.Clipboard]::Clear()
    if($case.id -eq 'mixed'){Copy-PageLogo $front $dir}
    python "$PSScriptRoot\drive.py" $dir $case.id $process.Id $Cards 2>"$dir\driver.error"
    if($LASTEXITCODE -ne 0){throw 'Input channel error'}
    Start-Sleep -Milliseconds 650
    $clip=Read-Clip $dir
    Write-Record "$dir\clip.json" $clip
    $added=@(Get-ChildItem -LiteralPath $downloads -File | ForEach-Object { $_.Name.ToString() } | Where-Object {$_ -notin $existing})
    Write-Record "$dir\downloads.json" @{added=$added}
    if($case.saveAs -and [Foreground]::IsWindow($modal)){
      'open'|Set-Content "$dir\unresolved-modal"
      if([Foreground]::GetForegroundWindow() -eq $modal){[Windows.Forms.SendKeys]::SendWait('{ESC}');Start-Sleep -Seconds 1}
      if([Foreground]::IsWindow($modal)){throw 'Unresolved modal'}
    }
    if($deck) {
      Write-Record "$dir\after.json" (Get-SlideState $deck)
      Write-Record "$dir\deck.json" @{name=$deck.FullName;saved=$deck.Saved;pages=$deck.Slides.Count;w=$deck.PageSetup.SlideWidth;h=$deck.PageSetup.SlideHeight;unchanged=((Get-FileHash $file).Hash -eq $original)}
      $deck.Slides.Item($deck.Slides.Count).Export("$dir\last.png","PNG",1280)
      $deck.Slides.Item(1).Export("$dir\cover.png","PNG",1280)
    }
    if($case.id -in 'logo','photo','mixed' -and $clip.width){
      $ppt=New-Object -ComObject PowerPoint.Application
      if($ppt.Presentations.Count -ne 0){throw "Close other presentations before verifying paste"}
      $file=Join-Path $work (Split-Path -Leaf $Report)
      [IO.File]::WriteAllBytes($file,[IO.File]::ReadAllBytes($Report))
      $deck=$ppt.Presentations.Open($file,0,0,-1)
      $pasted=$deck.Slides.Item(1).Shapes.Paste()
      Write-Record "$dir\paste.json" @{count=$pasted.Count;type=$pasted.Item(1).Type;w=$pasted.Width;h=$pasted.Height}
      $pasted.Item(1).Export("$dir\pasted.png",2)
    }
    if($case.id -eq 'handoff'){$target=[IO.Path]::ChangeExtension($file,'.pdf')}
    if(($attachment -or $case.id -eq 'handoff') -and (Test-Path -LiteralPath $target)){
      if($clip.files.Count -eq 1 -and $clip.files[0] -eq $target){
        $dest=(mkdir "$dir\paste").FullName
        $sh=New-Object -ComObject Shell.Application
        $sh.NameSpace($dest).Self.InvokeVerb('Paste')
        Start-Sleep -Seconds 2
      }
      if($attachment){Move-Item -LiteralPath $target -Destination $work}
    }
    if((Get-FileHash $Report).Hash -ne $original){throw 'Source changed'}
    'verified'|Set-Content "$dir\collected"
  }finally{
    if($process -and !$process.HasExited){$process.Kill();$process.WaitForExit()}
    if($browser -and [Foreground]::IsWindow([IntPtr]$browser) -and $browser -in @(Get-ChromeWindows)){
      [void][Foreground]::PostMessage([IntPtr]$browser,16,[IntPtr]::Zero,[IntPtr]::Zero)
    }
    if($deck -and $deck.FullName -and $deck.FullName.StartsWith("$work\",[StringComparison]::OrdinalIgnoreCase)){$deck.Saved=-1;$deck.Close()}
    Start-Sleep -Seconds 1
  }
}
foreach($c in $cases){
  if(!$Ids -or $c.id -in $Ids){
    if(Test-Path "$OutputDir\$($c.id)"){throw "Use a new folder for $($c.id)"}
    try{Invoke-RealCase $c}
    catch{($_|Out-String)+$_.ScriptStackTrace|Set-Content -Encoding utf8 "$OutputDir\$($c.id)-error.txt"}
  }
}

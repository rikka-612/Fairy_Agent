# Run after the interactive series, outside the clock. Compare every rendered slide.
param([Parameter(Mandatory)] [string[]]$OutputDirs)
$ErrorActionPreference='Stop'
$ppt=New-Object -ComObject PowerPoint.Application
if($ppt.Presentations.Count -ne 0){throw 'Close other presentations before comparing'}
function Get-SlideHashes($File,$Frame) {
  $opened=$ppt.Presentations.Open($File,-1,0,0)
  try{
    foreach($slide in $opened.Slides){
      $slide.Export($Frame,'PNG',1280)
      (Get-FileHash $Frame).Hash
      Remove-Item -LiteralPath $Frame
    }
  }finally{$opened.Close()}
}
foreach($folder in $OutputDirs) {
  $dir=(Resolve-Path "$folder\dialog").Path
  $original=(Get-Content "$dir\start.json" -Raw -Encoding utf8|ConvertFrom-Json).report
  $copy="$dir\files\组会分享版.pptx"
  $source=Get-ChildItem "$dir\files" -Filter '*.pptx'|Where-Object {$_.FullName -ne $copy -and (Get-FileHash $_.FullName).Hash -eq $original}
  if(!($source -and (Test-Path $copy))){throw 'Missing source or output'}
  $temp=Join-Path $dir (([guid]::NewGuid().ToString())+'.png')
  $a=@(Get-SlideHashes $source.FullName $temp)
  $b=@(Get-SlideHashes $copy $temp)
  @{count=$b.Count;source=$a;copy=$b;match=($a.Count -gt 0 -and ($a -join ',') -eq ($b -join ','))}|ConvertTo-Json|Set-Content -Encoding UTF8 "$dir\reopen.json"
}

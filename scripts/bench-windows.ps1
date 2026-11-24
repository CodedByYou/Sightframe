# Compare NotePad Pro with Windows Notepad: time until each shows its main
# window (not "file fully loaded"), and its working set.
#
# Valid for classic notepad.exe (Windows Server, Windows 10). On Windows 11 the
# Store Notepad may hand the file to an already-running process, which makes
# its numbers meaningless: close all Notepad windows first, and prefer a
# server. For NotePad Pro alone, NOTEPADPRO_STARTUP_PROBE=1 prints exact
# startup_ms / ready_ms. Run on the Windows machine:
#   powershell -ExecutionPolicy Bypass -File scripts\bench-windows.ps1 -NotePadPro C:\path\notepadpro.exe -File C:\path\appsettings.json
# Repeat with a big log (100 MB, 1.5 GB) to see the difference grow: NotePad Pro
# opens logs over 8 MB in its large-file viewer, which reads only what is shown.
param(
    [Parameter(Mandatory = $true)][string]$NotePadPro,
    [Parameter(Mandatory = $true)][string]$File,
    [int]$Runs = 5
)

function Measure-Open([string]$exe, [string]$file, [hashtable]$envVars) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    foreach ($k in $envVars.Keys) { [Environment]::SetEnvironmentVariable($k, $envVars[$k], 'Process') }
    $p = Start-Process -FilePath $exe -ArgumentList "`"$file`"" -PassThru
    # A visible main window is the moment the user can start reading.
    while ($p.MainWindowHandle -eq 0 -and -not $p.HasExited -and $sw.Elapsed.TotalSeconds -lt 120) {
        Start-Sleep -Milliseconds 5
        $p.Refresh()
    }
    $ms = $sw.Elapsed.TotalMilliseconds
    Start-Sleep -Milliseconds 800   # let it finish loading before reading memory
    $p.Refresh()
    $mem = if ($p.HasExited) { 0 } else { [math]::Round($p.WorkingSet64 / 1MB) }
    if (-not $p.HasExited) { $p.CloseMainWindow() | Out-Null; Start-Sleep -Milliseconds 300; if (-not $p.HasExited) { $p.Kill() } }
    foreach ($k in $envVars.Keys) { [Environment]::SetEnvironmentVariable($k, $null, 'Process') }
    [pscustomobject]@{ App = (Split-Path $exe -Leaf); WindowMs = [math]::Round($ms); WorkingSetMB = $mem }
}

$results = @()
for ($i = 0; $i -lt $Runs; $i++) {
    $results += Measure-Open "notepad.exe" $File @{}
    $results += Measure-Open $NotePadPro $File @{}
}
$results | Group-Object App | ForEach-Object {
    $w = $_.Group | Measure-Object WindowMs -Average -Minimum
    $m = $_.Group | Measure-Object WorkingSetMB -Average
    [pscustomobject]@{ App = $_.Name; AvgWindowMs = [math]::Round($w.Average); BestWindowMs = $w.Minimum; AvgMemoryMB = [math]::Round($m.Average) }
} | Format-Table -AutoSize

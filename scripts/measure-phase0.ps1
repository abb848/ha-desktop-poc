<#
.SYNOPSIS
  Phase 0 measurements: engine idle memory, ui cold/warm open time, ui memory.
  Uses a separate profile ("measure") so the normal settings are untouched.

.EXAMPLE
  cargo build --release; .\scripts\measure-phase0.ps1 -Runs 5
#>
param(
    [int]$Runs = 5,
    [string]$Bin = (Join-Path $PSScriptRoot '..\target\release'),
    [string]$Out = (Join-Path $PSScriptRoot '..\target\measure-phase0.json')
)
$ErrorActionPreference = 'Stop'
$env:HA_DESKTOP_POC_PROFILE = 'measure'
$engineExe = (Resolve-Path (Join-Path $Bin 'ha-desktop-poc.exe')).Path
$cfgDir = Join-Path $env:APPDATA 'abb848\HA Desktop POC (measure)\config'
$dataDir = Join-Path $env:LOCALAPPDATA 'abb848\HA Desktop POC (measure)\data'
$metricsFile = Join-Path $dataDir 'metrics.jsonl'

Add-Type -Namespace M -Name User32 -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessage(System.IntPtr hWnd, uint msg, System.IntPtr w, System.IntPtr l);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(System.IntPtr hWnd);
'@

function Now-Ms { [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() }

function Wait-Until([scriptblock]$Cond, [int]$TimeoutMs = 10000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $TimeoutMs) { $r = & $Cond; if ($r) { return $r }; Start-Sleep -Milliseconds 20 }
    return $null
}

function Get-Engine { Get-Process -Name 'ha-desktop-poc' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $engineExe } | Select-Object -First 1 }
function Get-Ui { Get-Process -Name 'ha-desktop-poc-ui' -ErrorAction SilentlyContinue | Select-Object -First 1 }

function Get-Tree([int]$RootPid) {
    $all = Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name
    $ids = New-Object System.Collections.Generic.List[int]; $ids.Add($RootPid)
    $i = 0
    while ($i -lt $ids.Count) { foreach ($p in $all) { if ($p.ParentProcessId -eq $ids[$i] -and -not $ids.Contains([int]$p.ProcessId)) { $ids.Add([int]$p.ProcessId) } }; $i++ }
    return $ids
}

# Private working set ("Memory" in Task Manager) and private bytes, summed over a process tree.
function Get-TreeMemory([int]$RootPid, [switch]$SelfOnly) {
    $ids = if ($SelfOnly) { @($RootPid) } else { Get-Tree $RootPid }
    $perf = @(Get-CimInstance Win32_PerfRawData_PerfProc_Process -Property IDProcess, Name, WorkingSetPrivate, PrivateBytes |
        Where-Object { $ids -contains [int]$_.IDProcess })
    [pscustomobject]@{
        processes = $perf.Count
        names = (($perf | ForEach-Object { $_.Name -replace '#\d+$', '' } | Sort-Object -Unique) -join ', ')
        private_ws_mb = [math]::Round((($perf | Measure-Object WorkingSetPrivate -Sum).Sum) / 1MB, 1)
        private_bytes_mb = [math]::Round((($perf | Measure-Object PrivateBytes -Sum).Sum) / 1MB, 1)
    }
}

function Test-NoWebview([System.Diagnostics.Process]$Engine) {
    $Engine.Refresh()
    $mods = $Engine.Modules | Where-Object { $_.ModuleName -match 'WebView2|EmbeddedBrowser|msedge' } | ForEach-Object ModuleName
    $children = (Get-Tree $Engine.Id) | Where-Object { $_ -ne $Engine.Id } | ForEach-Object { (Get-Process -Id $_ -ErrorAction SilentlyContinue).ProcessName }
    $webChildren = $children | Where-Object { $_ -match 'msedgewebview2' }
    [pscustomobject]@{ ok = (-not $mods -and -not $webChildren); webview_modules = @($mods); webview_child_processes = @($webChildren) }
}

function Read-Metric([string]$Name, [long]$AfterTs) {
    if (-not (Test-Path $metricsFile)) { return $null }
    Get-Content $metricsFile | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.metric -eq $Name -and $_.ts_ms -ge $AfterTs } | Select-Object -Last 1
}

function Open-MainWindow {
    $t0 = Now-Ms
    Start-Process -FilePath $engineExe -WindowStyle Hidden | Out-Null
    $m = Wait-Until { Read-Metric 'main_window_open' $t0 } 10000
    if (-not $m) { throw 'main window did not open within 10 s' }
    [pscustomobject]@{ engine_ms = $m.ms; launch_to_shown_ms = ($m.ts_ms - $t0); process_cold = $m.extra.process_cold; window_cold = $m.extra.window_cold }
}

function Close-MainWindow {
    $ui = Get-Ui
    $h = $ui.MainWindowHandle
    if ($h -eq [IntPtr]::Zero) { throw 'ui has no visible main window' }
    [void][M.User32]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)  # WM_CLOSE
    return $ui
}

function Write-Settings([bool]$KeepReady) {
    New-Item -ItemType Directory -Force $cfgDir | Out-Null
    $file = Join-Path $cfgDir 'settings.json'
    $s = if (Test-Path $file) { Get-Content $file -Raw | ConvertFrom-Json } else { [pscustomobject]@{} }
    $s | Add-Member -Force NoteProperty keep_ui_ready $KeepReady
    $s | ConvertTo-Json | Set-Content $file -Encoding ASCII
}

function Stop-Engine {
    if (Get-Engine) { & $engineExe --quit; [void](Wait-Until { -not (Get-Engine) -and -not (Get-Ui) } 8000) }
    if (Get-Engine) { throw 'engine did not quit' }
}

function Median($xs) { $s = @($xs | Sort-Object); if ($s.Count -eq 0) { return $null }; $s[[int][math]::Floor(($s.Count - 1) / 2)] }

$result = [ordered]@{
    date = (Get-Date).ToString('s')
    machine = "$((Get-CimInstance Win32_Processor).Name.Trim()), $([math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)) GB RAM, $((Get-CimInstance Win32_OperatingSystem).Caption) $((Get-CimInstance Win32_OperatingSystem).Version)"
    webview2 = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' -ErrorAction SilentlyContinue).pv
}

Stop-Engine
Remove-Item -Recurse -Force $dataDir -ErrorAction SilentlyContinue
Write-Settings $false

# ---- 1. engine idle ----
Write-Host 'Engine idle (keep UI ready off)...'
Start-Process -FilePath $engineExe -ArgumentList '--background' -WindowStyle Hidden | Out-Null
$engine = Wait-Until { Get-Engine } 5000
Start-Sleep -Seconds 10
if (Get-Ui) { throw 'ui process should not run in background mode' }
$result.engine_idle = Get-TreeMemory $engine.Id -SelfOnly
$result.engine_idle_no_webview = Test-NoWebview $engine

# ---- 2. cold opens ----
Write-Host "Cold opens x$Runs..."
$cold = @(); $closeOk = @()
for ($i = 0; $i -lt $Runs; $i++) {
    $cold += Open-MainWindow
    if ($i -eq 0) { Start-Sleep -Seconds 5; $result.ui_window_open = Get-TreeMemory (Get-Ui).Id }
    Start-Sleep -Milliseconds 500
    $ui = Close-MainWindow
    $exited = Wait-Until { $ui.HasExited } 5000
    $closeOk += [bool]$exited
    Start-Sleep -Seconds 1
}
$result.cold_open = $cold
$result.cold_open_median_engine_ms = Median ($cold | ForEach-Object engine_ms)
$result.cold_open_median_launch_ms = Median ($cold | ForEach-Object launch_to_shown_ms)
$result.close_ends_ui_process = -not ($closeOk -contains $false)
$result.engine_after_close = Get-TreeMemory $engine.Id -SelfOnly
$result.engine_after_close_no_webview = Test-NoWebview $engine
Stop-Engine

# ---- 3. keep UI ready ----
Write-Host "Keep UI ready: preload and warm opens x$Runs..."
Write-Settings $true
Start-Process -FilePath $engineExe -ArgumentList '--background' -WindowStyle Hidden | Out-Null
$engine = Wait-Until { Get-Engine } 5000
$ui = Wait-Until { Get-Ui } 5000
Start-Sleep -Seconds 10
$result.ui_hidden_preloaded = Get-TreeMemory $ui.Id
$warm = @(); $stillRunning = @()
for ($i = 0; $i -lt $Runs; $i++) {
    $warm += Open-MainWindow
    Start-Sleep -Milliseconds 500
    $ui = Close-MainWindow
    Start-Sleep -Seconds 1
    $stillRunning += -not $ui.HasExited
}
Start-Sleep -Seconds 5
$result.ui_hidden_after_use = Get-TreeMemory (Get-Ui).Id
$result.warm_open = $warm
$result.warm_open_median_engine_ms = Median ($warm | ForEach-Object engine_ms)
$result.warm_open_median_launch_ms = Median ($warm | ForEach-Object launch_to_shown_ms)
$result.keep_ready_close_keeps_ui = -not ($stillRunning -contains $false)
$result.engine_keep_ready = Get-TreeMemory $engine.Id -SelfOnly
Stop-Engine
Write-Settings $false

$result | ConvertTo-Json -Depth 5 | Set-Content $Out -Encoding UTF8
$result | ConvertTo-Json -Depth 5

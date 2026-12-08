<#
.SYNOPSIS
  Automated 6 GB VRAM parameter, readiness, and live gameplay benchmark verifier for larp.
.DESCRIPTION
  Runs the Rust 6 GB VRAM parameter audit + larp-gpu unit tests, checks host readiness
  (GPU adapter, NVIDIA shader heap, Agility SDK D3D12Core.dll, DLSS/FSR, shader cache),
  and optionally launches the game (-RunGame) to collect in-game (non-menu) FPS, peak VRAM,
  per-pool hostmem breakdown, and screenshots into a machine-readable bench_report.json.
#>
param(
    [switch]$RunGame,
    [switch]$CompileOnly,
    [switch]$NoCapture,
    [switch]$CardTimes,
    [string]$GameExe = 'C:\Users\ADMIN\Downloads\GTA6.Xbox\game_scarlett_master.exe',
    [string]$LarpExe = 'C:\Users\ADMIN\code\larp\target\release\larp.exe',
    [string]$OutDir = "$env:LOCALAPPDATA\larp\bench\latest",
    [int]$TimeoutSeconds = 360,
    [int]$InGameSeconds = 35,
    [int]$StreamBudgetMb = 0
)

$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$report = [ordered]@{
    timestamp          = (Get-Date).ToString('o')
    git_branch         = (git rev-parse --abbrev-ref HEAD 2>$null)
    git_commit         = (git rev-parse --short HEAD 2>$null)
    param_audit_passed = $false
    unit_tests_passed  = $false
    env_checks         = [ordered]@{}
    gameplay           = [ordered]@{
        ran            = [bool]$RunGame
        reached_ingame = $false
        peak_vram_mib  = 0
        ingame_avg_fps = $null
        ingame_min_fps = $null
        screenshots    = @()
        top_pools      = @()
        exit_code      = $null
        pipelines_left = $null
    }
    gates              = [ordered]@{}
}

Write-Host "=== [1/3] Running 6 GB VRAM Parameter Audit ==="
$auditOut = & cargo test -p larp-gpu --lib vram_audit_tests -- --nocapture 2>&1
$report.param_audit_passed = ($LASTEXITCODE -eq 0)
$auditOut | ForEach-Object { Write-Host $_ }

Write-Host "`n=== [2/3] Checking Host & Runtime Readiness ==="
$smi = (& nvidia-smi --query-gpu=name,memory.total,memory.used --format=csv,noheader,nounits 2>$null)
$report.env_checks.gpu = if ($smi) { $smi.Trim() } else { "unknown" }

$nvProfile = if (Test-Path $LarpExe) { (& $LarpExe nv-profile 2>&1 | Out-String).Trim() } else { "larp.exe not built" }
$report.env_checks.nv_profile = $nvProfile
$report.env_checks.agility_sdk_present = Test-Path (Join-Path (Split-Path $LarpExe) 'D3D12\D3D12Core.dll')
$report.env_checks.dlss_present = Test-Path (Join-Path (Split-Path $LarpExe) 'dlss\nvngx_dlss.dll')
$report.env_checks.shader_replace_present = Test-Path 'C:\Users\ADMIN\code\larp\target\shader-replace'
$cacheCount = (Get-ChildItem "$env:LOCALAPPDATA\larp\cache\pipelines" -Recurse -File -ErrorAction SilentlyContinue | Measure-Object).Count
$report.env_checks.cached_pipeline_files = $cacheCount

Write-Host "  GPU                : $($report.env_checks.gpu)"
Write-Host "  nv-profile         : $($report.env_checks.nv_profile -replace "`r?`n", ' | ')"
Write-Host "  Agility SDK (620)  : $($report.env_checks.agility_sdk_present)"
Write-Host "  DLSS DLL           : $($report.env_checks.dlss_present)"
Write-Host "  Cached PSO files   : $cacheCount"

if ($RunGame) {
    Write-Host "`n=== [3/3] Running Live Gameplay Benchmark ==="
    if (-not (Test-Path $LarpExe)) { throw "Missing $LarpExe — run cargo build --release -p larp first." }
    if (-not (Test-Path $GameExe)) { throw "Missing $GameExe" }

    Add-Type -AssemblyName System.Drawing
    Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class BenchWin32 {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
}
"@

    $inputScript = Join-Path $OutDir 'input_script.txt'
    $steps = @("# Auto-press A to enter gameplay, then move (WASD/stick) and pan camera continuously")
    for ($t = 15; $t -le 175; $t += 12) { $steps += "${t}s press A 250" }
    for ($t = 180; $t -le $TimeoutSeconds; $t += 12) {
        $steps += "${t}s stick l 0 0.85"
        $steps += "$($t + 1)s stick r 0.35 0"
        $steps += "$($t + 3)s stick l 0.65 0.65"
        $steps += "$($t + 4)s stick r -0.35 0"
        $steps += "$($t + 6)s stick l -0.65 0.65"
        $steps += "$($t + 7)s stick r 0.25 0"
        $steps += "$($t + 9)s stick l 0 -0.7"
        $steps += "$($t + 11)s stick r 0 0"
        $steps += "$($t + 11)s stick l 0 0"
    }
    $steps | Out-File -FilePath $inputScript -Encoding ascii

    $logPath = Join-Path $OutDir 'larp_stdout.log'
    $errPath = Join-Path $OutDir 'larp_stderr.log'
    $csvPath = Join-Path $OutDir 'telemetry.csv'
    Remove-Item $logPath,$errPath,$csvPath -ErrorAction SilentlyContinue
    "timestamp,vram_mib,gpu_util,fps,draws,being_made,phase" | Out-File $csvPath -Encoding utf8

    $captureDir = Join-Path $OutDir 'captures'
    New-Item -ItemType Directory -Force -Path $captureDir | Out-Null
    Get-ChildItem $captureDir -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue

    if (-not $env:LARP_SHADER_REPLACE)   { $env:LARP_SHADER_REPLACE = 'C:\Users\ADMIN\code\larp\target\shader-replace' }
    $dlssDir = Join-Path (Split-Path $LarpExe) 'dlss'
    if (Test-Path (Join-Path $dlssDir 'nvngx_dlss.dll')) { $env:LARP_DLSS_PATH = $dlssDir }
    if (-not $env:LARP_PRELOAD_THREADS)  { $env:LARP_PRELOAD_THREADS  = '4' }
    if (-not $NoCapture) {
        $env:LARP_CAPTURE = $captureDir
    } else {
        Remove-Item Env:LARP_CAPTURE -ErrorAction SilentlyContinue
    }
    if ($CardTimes) {
        $env:LARP_CARD_TIMES = '1'
    } else {
        Remove-Item Env:LARP_CARD_TIMES -ErrorAction SilentlyContinue
    }
    if (-not $env:LARP_RESOLUTION)       { $env:LARP_RESOLUTION       = '1920x1080' }
    if (-not $env:LARP_PIPELINE_WAIT_MS) { $env:LARP_PIPELINE_WAIT_MS = '0' }
    $env:LARP_SKIP_BINK = '1'
    $env:LARP_CONTROLS = 'auto'
    $env:LARP_INPUT_SCRIPT = $inputScript
    $env:LARP_DISPLAY_MODE = 'windowed'
    Remove-Item Env:LARP_D3D12_DRED -ErrorAction SilentlyContinue

    $argList = @('run', $GameExe, '--console', 'series-s', '--execute')
    if ($StreamBudgetMb -gt 0) { $argList += @('--stream-budget', "$StreamBudgetMb") }
    $proc = Start-Process -FilePath $LarpExe `
        -ArgumentList $argList `
        -RedirectStandardOutput $logPath `
        -RedirectStandardError $errPath `
        -PassThru

    $start = Get-Date
    $inGame = $false
    $inGameAt = $null
    $inGameFps = [System.Collections.Generic.List[double]]::new()
    $shots = [System.Collections.Generic.List[string]]::new()
    $peakVram = 0
    $lastBeingMade = $null

    while (-not $proc.HasExited -and ((Get-Date) - $start).TotalSeconds -lt $TimeoutSeconds) {
        Start-Sleep -Seconds 3
        $proc.Refresh()
        if ($proc.HasExited) { break }

        $vram = 0; $gpu = 0; $pwr = ""; $clk = ""; $tmp = ""
        $q = (& nvidia-smi --query-gpu=memory.used,utilization.gpu,power.draw,clocks.gr,temperature.gpu --format=csv,noheader,nounits 2>$null)
        if ($q) {
            $p = ($q -split ',').Trim()
            if ($p.Length -ge 2) {
                [int]::TryParse($p[0], [ref]$vram) | Out-Null
                [int]::TryParse($p[1], [ref]$gpu) | Out-Null
            }
            if ($p.Length -ge 5) { $pwr = $p[2]; $clk = $p[3]; $tmp = $p[4] }
        }
        if ($vram -gt $peakVram) { $peakVram = $vram }

        $fps = $null; $draws = 0
        if (Test-Path $errPath) {
            $tail = Get-Content $errPath -Tail 35 -ErrorAction SilentlyContinue
            $fm = $tail | Select-String -Pattern '(\d+(?:\.\d+)?)\s*fps.*,\s*(\d+)\s*draws/frame.*\((\d+)\s*being made\)'
            if ($fm) {
                $m = $fm[-1].Matches[0]
                $fps = [double]$m.Groups[1].Value
                $draws = [int]$m.Groups[2].Value
                $lastBeingMade = [int]$m.Groups[3].Value
            }
        }

        if (-not $inGame -and ($draws -ge 500)) {
            $inGame = $true
            $inGameAt = Get-Date
            Write-Host ("[{0:HH:mm:ss}] IN-GAME DETECTED (fps={1}, draws={2}, vram={3} MiB)" -f (Get-Date), $fps, $draws, $vram)
        }

        if ($inGame -and $fps -ne $null) { $inGameFps.Add($fps) }

        $phase = if ($inGame) { 'ingame' } elseif ($draws -gt 0) { 'menu' } else { 'startup' }
        $ts = (Get-Date).ToString('HH:mm:ss')
        "$ts,$vram,$gpu,$fps,$draws,$lastBeingMade,$phase" | Out-File $csvPath -Append -Encoding utf8
        Write-Host "[$ts] phase=$phase vram=${vram}MiB gpu=${gpu}% pwr=${pwr}W clk=${clk}MHz temp=${tmp}C fps=$fps draws=$draws being_made=$lastBeingMade"

        if (-not $NoCapture -and $inGame -and $shots.Count -lt 4) {
            $elapsed = ((Get-Date) - $inGameAt).TotalSeconds
            if ($elapsed -ge ($shots.Count * 12 + 35) -and $draws -ge 500) {
                # Trigger larp's native D3D12 backbuffer PNG capture via `now` file
                $beforePngs = @(Get-ChildItem $captureDir -Filter 'frame-*.png' -ErrorAction SilentlyContinue | Select-Object -ExpandProperty FullName)
                New-Item -ItemType File -Force -Path (Join-Path $captureDir 'now') | Out-Null
                Start-Sleep -Milliseconds 1200
                $afterPngs = @(Get-ChildItem $captureDir -Filter 'frame-*.png' -ErrorAction SilentlyContinue | Sort-Object LastWriteTime | Select-Object -ExpandProperty FullName)
                $newPng = $afterPngs | Where-Object { $beforePngs -notcontains $_ } | Select-Object -Last 1
                if ($newPng) {
                    $shotPath = Join-Path $OutDir ("ingame_{0}.png" -f ($shots.Count + 1))
                    Copy-Item $newPng $shotPath -Force
                    $shots.Add($shotPath)
                    Write-Host "[$ts] Native D3D12 in-game screenshot saved -> $shotPath"
                }
            }
        }

        if ($CompileOnly -and $lastBeingMade -ne $null -and $lastBeingMade -eq 0 -and $draws -gt 0) {
            Write-Host "[$ts] All shaders compiled and cached! Stopping cleanly (-CompileOnly)..."
            break
        }

        if ($inGame -and ($NoCapture -or $shots.Count -ge 4) -and ((Get-Date) - $inGameAt).TotalSeconds -ge $InGameSeconds) {
            break
        }
    }

    if (-not $proc.HasExited) {
        $null = $proc.CloseMainWindow()
        if (-not $proc.WaitForExit(5000)) {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        }
    }

    $report.gameplay.reached_ingame = $inGame
    $report.gameplay.peak_vram_mib = $peakVram
    $report.gameplay.screenshots = $shots.ToArray()
    $report.gameplay.pipelines_left = $lastBeingMade
    $report.gameplay.exit_code = if ($proc.HasExited) { $proc.ExitCode } else { 0 }
    if ($inGameFps.Count -gt 0) {
        $stats = $inGameFps | Measure-Object -Average -Minimum
        $report.gameplay.ingame_avg_fps = [math]::Round($stats.Average, 1)
        $report.gameplay.ingame_min_fps = [math]::Round($stats.Minimum, 1)
    }
    if (Test-Path $errPath) {
        $memLines = Select-String -Path $errPath -Pattern "the card's budget:" | Select-Object -Last 3 -ExpandProperty Line
        $report.gameplay.top_pools = @($memLines)
    }
}

$report.gates.param_audit = $report.param_audit_passed
if ($RunGame) {
    $report.gates.vram_under_6gb = ($report.gameplay.peak_vram_mib -le 5600)
    $report.gates.reached_ingame = $report.gameplay.reached_ingame
    $report.gates.fps_ge_30 = ($report.gameplay.ingame_avg_fps -ne $null -and $report.gameplay.ingame_avg_fps -ge 30.0)
}

$jsonPath = Join-Path $OutDir 'bench_report.json'
$report | ConvertTo-Json -Depth 6 | Out-File -FilePath $jsonPath -Encoding utf8
Write-Host "`nReport written to: $jsonPath"
if (-not $report.param_audit_passed) { exit 1 }

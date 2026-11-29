# Automated headless-desktop benchmark for VIctory-NVIDIA on this PC (RTX 4050 6 GB / i5-13420H / 16 GB RAM).
# Runs victory.exe on an isolated Windows desktop (WinSta0\VIctoryBenchmark) so it does not hijack focus,
# auto-enters gameplay via VICTORY_KEYS, samples GPU/VRAM/RAM/Commit via nvidia-smi & GlobalMemoryStatusEx,
# and parses the run log for FPS, Frame Gen, DLSS status, VRAM budget, submit-thread ms, and residency waits.
param(
    [string]$Label = 'iter1',
    [ValidateSet('1', '2', '3')][string]$Mode = '1',
    [ValidateSet('release', 'diag')][string]$Build = 'release',
    [ValidateSet('off', 'quality', 'balanced')][string]$Dlss,
    [switch]$NoFrameGen,
    [int]$Seconds = 220,
    [int]$GameplaySeconds = 60,
    [ValidateRange(0, 32768)][int]$MinCommitFreeMiB = 0,
    [switch]$Hidden,
    [switch]$NoCapture,
    [switch]$HighPriority,
    [hashtable]$ExtraEnv = @{}
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $repo "target\$Build\victory.exe"
if (-not (Test-Path $exe)) { throw "Missing $exe - build $Build first." }
if (Get-Process victory -ErrorAction SilentlyContinue) { throw 'Another victory.exe is already running.' }

$gameDir = $null
$toml = Join-Path $repo 'victory.toml'
if (Test-Path $toml) {
    foreach ($line in Get-Content $toml) {
        if ($line -match "^\s*game_dir\s*=\s*['""]([^'""]+)['""]") { $gameDir = $Matches[1]; break }
    }
}
if (-not $gameDir -or -not (Test-Path (Join-Path $gameDir 'game_scarlett_master.exe'))) {
    throw "Game executable not found from victory.toml"
}
$gameExe = Join-Path $gameDir 'game_scarlett_master.exe'

$runDir = Join-Path $env:LOCALAPPDATA ("victory\bench-nvidia-$Label-" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Force -Path $runDir | Out-Null
$benchLog = Join-Path $runDir 'game.log'
$perfCsv = Join-Path $runDir 'resources.csv'

# Copy save data so benchmarks never corrupt the user's real saves
$srcData = Join-Path $env:LOCALAPPDATA 'victory\data'
$runData = Join-Path $runDir 'data'
if (Test-Path $srcData) {
    Copy-Item -LiteralPath $srcData -Destination $runData -Recurse -Force
} else {
    New-Item -ItemType Directory -Force -Path $runData | Out-Null
}

# Build isolated launcher script for the hidden desktop
$dlssMode = if ($Dlss) { $Dlss } elseif ($Mode -eq '2') { 'balanced' } else { 'quality' }
$useFg = $Mode -ne '3' -and -not $NoFrameGen -and $dlssMode -ne 'off'

$envLines = @(
    "`$env:VICTORY_GAME_DIR = '$gameDir'"
    "`$env:VICTORY_DATA_DIR = '$runData'"
)
foreach ($k in $ExtraEnv.Keys) {
    $v = [string]$ExtraEnv[$k]
    $envLines += "`$env:$k = '$v'"
}

$runnerPs1 = Join-Path $runDir 'run-bench.ps1'
$fgFlag = if ($useFg) { '-FrameGen -FrameGenX 2' } else { '-NoFrameGenReady' }
$shotsDir = Join-Path $runDir 'shots'
New-Item -ItemType Directory -Force -Path $shotsDir | Out-Null

$moreObj = [ordered]@{
    VICTORY_LOG                      = 'warn,victory_gpu::host=info,victory_gpu::streamline=info,victory_gpu::heap_marks=info,victory_gpu::shadow=info,victory_gpu::tiles=info,victory_gpu::residency=info,victory_gpu::frame_times=info'
    VICTORY_KEYS                     = '20:Enter,30:Enter,40:Enter,50:Enter,60:Enter,75:Enter,90:Enter,105:Enter,120:Enter'
    VICTORY_LEVELS_ON_DEMAND         = '1'
    VICTORY_LEVELS_MIN_KB            = '256'
    VICTORY_CARD_BUFFERS_MIN_KB      = '64'
    VICTORY_CARD_BUFFERS_MB          = '896'
    VICTORY_CARD_ROOM_FOR_TARGETS_MB = '1536'
    VICTORY_KEEP_FREED               = '1'
    VICTORY_POOL_SMALL               = '0'
    VICTORY_TEXTURE_ROOM_PERCENT     = $(if ($useFg) { '80' } else { '86' })
    VICTORY_TEXTURE_STAGE_MS         = '16'
    VICTORY_HELPER_PRIORITY          = '1'
    VICTORY_TEXSPK_PASS_MS           = '8'
    VICTORY_PASSES_HOT               = '1'
    VICTORY_FAST_CORES               = '2'
    VICTORY_THIN_THREADS             = '6'
    VICTORY_UNDER_THREADS            = '4'
    VICTORY_LAND_THREADS             = '4'
    VICTORY_VIEW_THREADS             = '4'
    VICTORY_PIPELINE_WORKERS         = '3'
    VICTORY_DSTORAGE_WORKERS         = '4'
    VICTORY_DSTORAGE_IO              = 'direct'
    VICTORY_PLACED_ORDER             = '1'
    VICTORY_PIPELINE_BOOK            = '1'
}
if (-not $useFg) {
    $moreObj['VICTORY_FRAMEGEN'] = ''
    $moreObj['VICTORY_FSR_FRAMEGEN'] = ''
    $moreObj['VICTORY_FRAMEGEN_X'] = ''
}
if (-not $NoCapture) {
    $moreObj['VICTORY_CAPTURE'] = $shotsDir
    $moreObj['VICTORY_CAPTURE_WORLD'] = '1'
    $moreObj['VICTORY_CAPTURE_WORLD_ALSO'] = '120,160'
}
foreach ($k in $ExtraEnv.Keys) { $moreObj[$k] = [string]$ExtraEnv[$k] }
$moreLines = $moreObj.GetEnumerator() | ForEach-Object { "    $($_.Key) = '$($_.Value -replace "'", "''")'" }
$moreHash = "@{`n$($moreLines -join "`n")`n}"

$runnerBody = @"
$($envLines -join "`n")
`$more = $moreHash
& '$repo\scripts\play-foxhound.ps1' -Exe '$gameExe' -Build $Build -SeriesS -Dlss $dlssMode -FgType dlss -Fps 1000 $fgFlag -IgnoreSavedSettings -More `$more *> '$benchLog'
"@
Set-Content -LiteralPath $runnerPs1 -Value $runnerBody -Encoding UTF8

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
public static class VictoryBenchDesktop {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct Startup {
        public int size;
        public string reserved, desktop, title;
        public int x, y, width, height, columns, rows, fill, flags;
        public short show, reservedSize;
        public IntPtr reservedPtr, input, output, error;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo {
        public IntPtr process, thread;
        public int pid, tid;
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr mode, int flags, int access, IntPtr security);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcess(string app, StringBuilder command, IntPtr processAttributes, IntPtr threadAttributes,
        bool inheritHandles, int flags, IntPtr environment, string directory, ref Startup startup, out ProcessInfo info);
    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);
    [StructLayout(LayoutKind.Sequential)]
    public struct Memory {
        public uint size, load;
        public ulong physical, free, commitLimit, commitFree, virtualTotal, virtualFree, extended;
    }
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GlobalMemoryStatusEx(ref Memory status);
    public static Memory Stats() {
        Memory sample = new Memory { size = (uint)Marshal.SizeOf(typeof(Memory)) };
        GlobalMemoryStatusEx(ref sample);
        return sample;
    }
    private static IntPtr keepDesktop;
    public static int Start(string shell, string command, string directory) {
        const string name = "VIctoryBenchmark";
        IntPtr desktop = CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, 0x1FF, IntPtr.Zero);
        if (desktop == IntPtr.Zero) throw new Win32Exception();
        keepDesktop = desktop;
        Startup startup = new Startup { size = Marshal.SizeOf(typeof(Startup)), desktop = @"WinSta0\" + name };
        ProcessInfo info;
        if (!CreateProcess(shell, new StringBuilder(command), IntPtr.Zero, IntPtr.Zero, false,
            0x08000000, IntPtr.Zero, directory, ref startup, out info)) throw new Win32Exception();
        CloseHandle(info.thread);
        CloseHandle(info.process);
        return info.pid;
    }
}
'@

$pwsh = (Get-Command powershell).Source
if ($Hidden) {
    $cmd = "`"$pwsh`" -NoProfile -ExecutionPolicy Bypass -File `"$runnerPs1`""
    $shellPid = [VictoryBenchDesktop]::Start($pwsh, $cmd, $repo)
    Write-Host "Benchmark started (hidden desktop): $runDir (shell PID $shellPid, duration ${Seconds}s)"
} else {
    $proc = Start-Process -FilePath $pwsh -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $runnerPs1) -WorkingDirectory $repo -WindowStyle Normal -PassThru
    $shellPid = $proc.Id
    Write-Host "Benchmark started (VISIBLE on desktop): $runDir (shell PID $shellPid, duration ${Seconds}s)"
}

Add-Type -AssemblyName System.Drawing -ErrorAction SilentlyContinue
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class VictoryWinCapture {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
}
'@ -ErrorAction SilentlyContinue

function Save-GameScreenshot([System.Diagnostics.Process]$proc, [string]$outPath) {
    try {
        if (-not $proc -or $proc.MainWindowHandle -eq [IntPtr]::Zero) { return }
        $rect = New-Object VictoryWinCapture+RECT
        if (-not [VictoryWinCapture]::GetWindowRect($proc.MainWindowHandle, [ref]$rect)) { return }
        $w = $rect.Right - $rect.Left
        $h = $rect.Bottom - $rect.Top
        if ($w -lt 100 -or $h -lt 100) { return }
        $bmp = New-Object System.Drawing.Bitmap($w, $h)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($rect.Left, $rect.Top, 0, 0, $bmp.Size)
        $bmp.Save($outPath, [System.Drawing.Imaging.ImageFormat]::Png)
        $g.Dispose(); $bmp.Dispose()
        Write-Host "Saved screenshot: $outPath (${w}x${h})"
    } catch {}
}

$sw = [Diagnostics.Stopwatch]::StartNew()
$vproc = $null
$worldStartSec = $null
$outcome = 'Time limit reached'
$lowCommitSamples = 0
$shotMarks = @(10, 30, 52)
$shotsTaken = @{}
try {
    while ($sw.Elapsed.TotalSeconds -lt $Seconds) {
        if ($null -eq $vproc) {
            $child = Get-CimInstance Win32_Process -Filter "Name='victory.exe' AND ParentProcessId=$shellPid" | Select-Object -First 1
            if ($child) { $vproc = Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue }
            if ($vproc) {
                if ($HighPriority) {
                    try { $vproc.PriorityClass = 'High' } catch {}
                }
                Write-Host "victory.exe PID $($vproc.Id) detected at $([math]::Round($sw.Elapsed.TotalSeconds,1))s"
            }
        }
        if ($vproc) {
            $vproc.Refresh()
            if ($vproc.HasExited) {
                $outcome = 'Game exited early'
                Write-Host "victory.exe exited early at $([math]::Round($sw.Elapsed.TotalSeconds,1))s (code $($vproc.ExitCode))"
                break
            }
            $gpu = (nvidia-smi --query-gpu=utilization.gpu,memory.used,temperature.gpu --format=csv,noheader,nounits) -split ',\s*'
            $mem = [VictoryBenchDesktop]::Stats()
            [pscustomobject]@{
                Second        = [math]::Round($sw.Elapsed.TotalSeconds, 1)
                WorkingSetMiB = [math]::Round($vproc.WorkingSet64 / 1MB)
                PrivateMiB    = [math]::Round($vproc.PrivateMemorySize64 / 1MB)
                GpuPercent    = [int]$gpu[0]
                GpuUsedMiB    = [int]$gpu[1]
                GpuTempC      = [int]$gpu[2]
                RamFreeMiB    = [math]::Round($mem.free / 1MB)
                CommitFreeMiB = [math]::Round($mem.commitFree / 1MB)
                CommitLimitMiB = [math]::Round($mem.commitLimit / 1MB)
            } | Export-Csv -LiteralPath $perfCsv -Append -NoTypeInformation
            if ($mem.commitFree -lt $MinCommitFreeMiB * 1MB) {
                $lowCommitSamples++
                if ($lowCommitSamples -ge 3) {
                    $outcome = 'Windows commit guard stopped the run'
                    Write-Host "Stopping benchmark after three samples below ${MinCommitFreeMiB} MiB of free commit."
                    break
                }
            } else {
                $lowCommitSamples = 0
            }
        }
        # Detect entry into actual 3D gameplay (>=500 draws/frame) and sample for $GameplaySeconds
        if ($GameplaySeconds -gt 0 -and $null -eq $worldStartSec -and (Test-Path $benchLog)) {
            $hit = Select-String -Path $benchLog -Pattern ' ([5-9]\d{2}|[1-9]\d{3,}) draws/frame' -Quiet -ErrorAction SilentlyContinue
            if ($hit) {
                $worldStartSec = $sw.Elapsed.TotalSeconds
                Write-Host "In-game 3D world detected at $([math]::Round($worldStartSec,1))s - sampling ${GameplaySeconds}s of gameplay..."
                if (-not $Hidden -and $vproc -and $vproc.MainWindowHandle -ne [IntPtr]::Zero) {
                    [void][VictoryWinCapture]::SetForegroundWindow($vproc.MainWindowHandle)
                }
            }
        }
        if ($null -ne $worldStartSec) {
            $inGameElapsed = $sw.Elapsed.TotalSeconds - $worldStartSec
            if (-not $Hidden) {
                foreach ($mark in $shotMarks) {
                    if ($inGameElapsed -ge $mark -and -not $shotsTaken.ContainsKey($mark)) {
                        $shotsTaken[$mark] = $true
                        Save-GameScreenshot -proc $vproc -outPath (Join-Path $shotsDir "ingame-${mark}s.png")
                    }
                }
            }
            if ($inGameElapsed -ge $GameplaySeconds) {
                $outcome = 'Requested 3D sample completed'
                Write-Host "Completed ${GameplaySeconds}s of in-game sampling at $([math]::Round($sw.Elapsed.TotalSeconds,1))s."
                break
            }
        }
        Start-Sleep -Seconds 1
    }
} finally {
    Get-CimInstance Win32_Process -Filter "Name='victory.exe' AND ParentProcessId=$shellPid" |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Stop-Process -Id $shellPid -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 1
}

# Summarize results (focused on in-game 3D world frames only, excluding logos/loading)
Write-Host "`n================ IN-GAME BENCHMARK SUMMARY ($Label) ================"
Write-Host "Run folder: $runDir"
Write-Host "Outcome: $outcome"
if (Test-Path $benchLog) {
    $lines = Get-Content $benchLog
    $fpsLines = @($lines | Where-Object { $_ -match '(\d+\.\d+) fps, (\d+\.\d+) ms/frame .*?(\d+) draws/frame' })
    $worldFps = @()
    $timing = $null
    foreach ($l in $lines) {
        if ($l -match 'frame times: (\d+) frames, median [\d.]+ ms, p95 [\d.]+, p99 [\d.]+, longest ([\d.]+); (\d+) over 50 ms, (\d+) over 100 ms') {
            $timing = [pscustomobject]@{
                Frames = [int]$Matches[1]
                LongestMs = [double]$Matches[2]
                Over50 = [int]$Matches[3]
                Over100 = [int]$Matches[4]
            }
        } elseif ($l -match '(\d+\.\d+) fps, (\d+\.\d+) ms/frame .*?(\d+) draws/frame') {
            $fps = [double]$Matches[1]; $ms = [double]$Matches[2]; $draws = [int]$Matches[3]
            if ($draws -ge 500) { $worldFps += [pscustomobject]@{ Fps = $fps; Ms = $ms; Draws = $draws; Timing = $timing } }
            $timing = $null
        }
    }
    $outOfVram = @($lines | Where-Object { $_ -match 'out of VRAM' }).Count
    $dlssLines = @($lines | Where-Object { $_ -match 'DLSS per frame:' })
    $fgLines = @($lines | Where-Object { $_ -match 'DLSS Frame Generation:' })
    $roomLines = @($lines | Where-Object { $_ -match "the texture queue's room:" })
    $prepLines = @($lines | Where-Object { $_ -match 'preparing per frame, the submitting thread:' })
    $resWaitLines = @($lines | Where-Object { $_ -match 'new memory waited for' })
    $tilesLines = @($lines | Where-Object { $_ -match 'textures with levels on demand:' })

    Write-Host "In-game samples (>=500 draws/frame): $($worldFps.Count) (total log samples: $($fpsLines.Count))"
    if ($worldFps.Count -gt 0) {
        $sortedFps = @($worldFps | ForEach-Object { $_.Fps } | Sort-Object)
        $sortedMs = @($worldFps | ForEach-Object { $_.Ms } | Sort-Object)
        $avg = ($sortedFps | Measure-Object -Average).Average
        $med = $sortedFps[[int][math]::Floor($sortedFps.Count / 2)]
        $p10 = $sortedFps[[int][math]::Floor($sortedFps.Count * 0.10)]
        $max = $sortedFps[-1]
        $p90Ms = $sortedMs[[int][math]::Min($sortedMs.Count - 1, [int][math]::Floor($sortedMs.Count * 0.90))]
        $maxMs = $sortedMs[-1]
        Write-Host ("In-Game FPS:       avg={0:N2}  median={1:N2}  p10(lows)={2:N2}  peak={3:N2}" -f $avg, $med, $p10, $max)
        Write-Host ("Interval-average frame time: p90={0:N1} ms  worst={1:N1} ms" -f $p90Ms, $maxMs)
        $timed = @($worldFps | ForEach-Object { $_.Timing } | Where-Object { $null -ne $_ })
        if ($timed.Count -gt 0) {
            $totals = $timed | Measure-Object -Property Frames, Over50, Over100 -Sum
            $longest = ($timed | Measure-Object -Property LongestMs -Maximum).Maximum
            Write-Host ("Presented frames: {0} sampled | {1} over 50 ms | {2} over 100 ms | longest {3:N1} ms" -f $totals[0].Sum, $totals[1].Sum, $totals[2].Sum, $longest)
        }
    }
    Write-Host "DLSS out-of-VRAM warnings: $outOfVram"
    if ($tilesLines.Count -gt 0) { Write-Host "Last Tiles: $($tilesLines[-1])" }
    if ($dlssLines.Count -gt 0) { Write-Host "Last DLSS:  $($dlssLines[-1])" }
    if ($fgLines.Count -gt 0) { Write-Host "Last FG:    $($fgLines[-1])" }
    if ($roomLines.Count -gt 0) { Write-Host "Last VRAM:  $($roomLines[-1])" }
    if ($prepLines.Count -gt 0) { Write-Host "Last Prep:  $($prepLines[-1])" }
    if ($resWaitLines.Count -gt 0) { Write-Host "Last Wait:  $($resWaitLines[-1])" }
}
if (Test-Path $perfCsv) {
    $rows = Import-Csv $perfCsv
    if ($rows.Count -gt 0) {
        $peakVram = ($rows | ForEach-Object { [int]$_.GpuUsedMiB } | Measure-Object -Maximum).Maximum
        $avgGpu = ($rows | ForEach-Object { [int]$_.GpuPercent } | Measure-Object -Average).Average
        $minCommit = ($rows | ForEach-Object { [int]$_.CommitFreeMiB } | Measure-Object -Minimum).Minimum
        $minRam = ($rows | ForEach-Object { [int]$_.RamFreeMiB } | Measure-Object -Minimum).Minimum
        $peakPriv = ($rows | ForEach-Object { [int]$_.PrivateMiB } | Measure-Object -Maximum).Maximum
        Write-Host ("Resources: peak VRAM={0} MiB | avg GPU={1:N1}% | peak private commit={2} MiB | min free commit={3} MiB | min available RAM={4} MiB" -f $peakVram, $avgGpu, $peakPriv, $minCommit, $minRam)
    }
}
$pngs = @(Get-ChildItem -LiteralPath $shotsDir -Filter '*.png' -ErrorAction SilentlyContinue | Sort-Object Name)
if ($pngs.Count -gt 0) {
    Write-Host "Screenshots captured ($($pngs.Count)): $shotsDir"
}

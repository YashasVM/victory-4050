# Tuned launcher for this PC:
#   HP Victus 15-fa1xxx
#   CPU:  Intel Core i5-13420H (4 P-cores / 8 P-threads + 4 E-cores / 4 E-threads = 12 logical CPUs)
#   GPU:  NVIDIA GeForce RTX 4050 Laptop GPU (6 GB VRAM, ~4.45 GB OS local budget, Ada Lovelace, DLSS + FG 2x)
#   RAM:  16 GB system RAM + pagefile
#   Panel: 1920x1080
#
# Addresses the bottlenecks observed in local run logs:
#   1. VRAM overflow (5014 MB used vs 4451 MB budget -> 590x DLSS "out of VRAM (39)", 0 FG frames, 28s residency waits)
#      -> VICTORY_LEVELS_ON_DEMAND=1, VICTORY_CARD_BUFFERS_MIN_KB=1024, VICTORY_CARD_BUFFERS_MB=512,
#         VICTORY_CARD_ROOM_FOR_TARGETS_MB=1536, VICTORY_KEEP_FREED=0, VICTORY_POOL_SMALL=1,
#         VICTORY_TEXTURE_ROOM_PERCENT=78 (FG on) / 85 (FG off).
#   2. Submitting-thread & hybrid CPU contention (53-75 ms/frame prepare, 8 pipeline workers + 12 dstorage workers)
#      -> VICTORY_HELPER_PRIORITY=1, VICTORY_TEXSPK_PASS_MS=8, VICTORY_PASSES_HOT=1, VICTORY_FAST_CORES=2,
#         VICTORY_THIN_THREADS=6, VICTORY_UNDER_THREADS=4, VICTORY_LAND_THREADS=4, VICTORY_VIEW_THREADS=4,
#         VICTORY_PIPELINE_WORKERS=3, VICTORY_DSTORAGE_WORKERS=4, VICTORY_DSTORAGE_IO=direct, VICTORY_PLACED_ORDER=1.
#   3. 1080p panel + 6 GB VRAM -> Series S profile (1080p output) + DLSS + optional DLSS Frame Gen 2x.
param(
    [ValidateSet('1', '2', '3', '4')][string]$Mode = '1',
    [string]$GameDir = '',
    [switch]$Preload
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent

function Get-ConfiguredGameDir {
    if ($GameDir -and (Test-Path (Join-Path $GameDir 'game_scarlett_master.exe'))) { return $GameDir }
    if ($env:VICTORY_GAME_DIR -and (Test-Path (Join-Path $env:VICTORY_GAME_DIR 'game_scarlett_master.exe'))) { return $env:VICTORY_GAME_DIR }
    $toml = Join-Path $repo 'victory.toml'
    if (Test-Path $toml) {
        foreach ($line in Get-Content $toml) {
            if ($line -match "^\s*game_dir\s*=\s*['""]([^'""]+)['""]") {
                if (Test-Path (Join-Path $Matches[1] 'game_scarlett_master.exe')) { return $Matches[1] }
            }
        }
    }
    return $null
}

$resolvedGameDir = Get-ConfiguredGameDir
if (-not $resolvedGameDir) {
    Write-Host 'Game folder not found. Set game_dir in victory.toml or pass -GameDir <path>.'
    exit 1
}
$gameExe = Join-Path $resolvedGameDir 'game_scarlett_master.exe'

$sl = Join-Path $repo 'nvidia-sdk\Streamline\bin\x64'
if (-not (Test-Path (Join-Path $sl 'sl.interposer.dll'))) {
    Write-Host 'NVIDIA Streamline files missing; downloading once (about 70 MB)...'
    & (Join-Path $PSScriptRoot 'get-nvidia-sdks.ps1')
}

$dlssMode = 'quality'
$useFrameGen = $true
$runPreload = [bool]$Preload
$label = ''

switch ($Mode) {
    '1' {
        $dlssMode = 'balanced'
        $useFrameGen = $true
        $label = 'RTX 4050 Recommended: Series S 1080p + DLSS Balanced + DLSS Frame Gen 2x'
    }
    '2' {
        $dlssMode = 'quality'
        $useFrameGen = $true
        $label = 'RTX 4050 Sharpest: Series S 1080p + DLSS Quality + DLSS Frame Gen 2x'
    }
    '3' {
        $dlssMode = 'balanced'
        $useFrameGen = $false
        $label = 'RTX 4050 Low Latency: Series S 1080p + DLSS Balanced (No Frame Gen)'
    }
    '4' {
        $dlssMode = 'balanced'
        $useFrameGen = $true
        $runPreload = $true
        $label = 'RTX 4050 Preload Shaders + Recommended (Series S 1080p + DLSS Balanced + FG 2x)'
    }
}

# Hardware-specific overrides for i5-13420H (4P+4E / 12T) + 16 GB RAM + RTX 4050 6 GB VRAM
$more = @{
    # --- 6 GB VRAM & 16 GB RAM budget tuning ---
    VICTORY_LEVELS_ON_DEMAND         = '1'      # Saves ~2.2+ GB VRAM (tiled mipmaps on demand)
    VICTORY_LEVELS_MIN_KB            = '1024'   # Keep small/medium lightmaps & face textures fully backed
    VICTORY_CARD_BUFFERS_MIN_KB      = '64'     # Keep small buffers on GPU (cuts snapshots 52ms -> 0.2ms)
    VICTORY_CARD_BUFFERS_MB          = '896'    # Prevents CPU snapshot explosion (52ms/frame) and flight stalls (39ms)
    VICTORY_CARD_ROOM_FOR_TARGETS_MB = '1536'   # Series S 1080p render target reserve (instead of 3072 MB)
    VICTORY_KEEP_FREED               = '1'      # Required for GPU stability
    VICTORY_POOL_SMALL               = '0'      # Safe against 4 KiB placement faults
    VICTORY_TEXTURE_ROOM_PERCENT     = $(if ($useFrameGen) { '80' } else { '86' }) # Keeps VRAM under 5,152 MB so DLSS Frame Gen 2x stays active
    VICTORY_TEXTURE_STAGE_MS         = '16'     # Let texture backlog drain cleanly

    # --- i5-13420H (4P/8T + 4E/4T = 12 logical CPUs) hybrid scheduling & pool sizing ---
    VICTORY_HELPER_PRIORITY          = '1'      # Submitting thread helpers above normal priority
    VICTORY_TEXSPK_PASS_MS           = '8'      # Batch texture passes within 8 ms
    VICTORY_PASSES_HOT               = '1'      # Keep helpers hot across submission
    VICTORY_FAST_CORES               = '2'      # Pin submitting thread + helpers to the 4 P-cores (8 P-threads)
    VICTORY_THIN_THREADS             = '6'      # Balanced for 12 logical CPUs without starving P-cores
    VICTORY_UNDER_THREADS            = '4'      # Matches 4 P-cores
    VICTORY_LAND_THREADS             = '4'      # Matches 4 P-cores
    VICTORY_VIEW_THREADS             = '4'      # Matches 4 P-cores
    VICTORY_PIPELINE_WORKERS         = '6'      # Faster shader/pipeline compilation so shaders/lighting don't stay missing
    VICTORY_DSTORAGE_WORKERS         = '4'      # Avoid spawning 12 I/O threads on 16 GB RAM
    VICTORY_DSTORAGE_IO              = 'direct' # Avoid bloating Windows standby file cache on 16 GB RAM
    VICTORY_PLACED_ORDER             = '1'      # Placed buffer copy ordering
}

Write-Host "============================================================"
Write-Host "  $label"
Write-Host "  CPU: i5-13420H (4P+4E) | GPU: RTX 4050 6 GB | RAM: 16 GB"
Write-Host "============================================================"

# Raise victory.exe process priority to High whenever a gameplay process appears
# (keeps watching past any preload process in Mode 4).
$null = Start-Job -ArgumentList $repo -ScriptBlock {
    param($r)
    $seen = @{}
    $end = (Get-Date).AddMinutes(45)
    while ((Get-Date) -lt $end) {
        $procs = Get-Process victory -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$r*" }
        foreach ($p in $procs) {
            if (-not $seen.ContainsKey($p.Id)) {
                try { $p.PriorityClass = 'High'; $seen[$p.Id] = $true } catch {}
            }
        }
        Start-Sleep -Seconds 3
    }
}

$opts = @{
    Exe     = $gameExe
    Build   = 'release'
    SeriesS = $true
    Dlss    = $dlssMode
    FgType  = 'dlss'
    Fps     = 1000
    More    = $more
}
if ($useFrameGen) {
    $opts.FrameGen = $true
    $opts.FrameGenX = 2
}
if ($runPreload) {
    $opts.Preload = $true
}

$env:VICTORY_GAME_DIR = $resolvedGameDir
$ErrorActionPreference = 'Continue'
& (Join-Path $PSScriptRoot 'play-foxhound.ps1') @opts

@echo off
setlocal
set "PS1=%~dp0scripts\play-rtx4050.ps1"
set "PSH=powershell"
where pwsh >nul 2>nul && set "PSH=pwsh"
if not exist "%PS1%" (
  echo Not found: %PS1%
  pause
  exit /b 1
)
set "PICK=%~1"
if not "%PICK%"=="" goto :run

echo ================================================================
echo   VIctory-NVIDIA - Tuned for HP Victus (i5-13420H / RTX 4050 6GB)
echo ================================================================
echo   1. Recommended : Series S 1080p + DLSS Balanced + Frame Gen 2x (best FPS + sharpness)
echo   2. Sharpest    : Series S 1080p + DLSS Quality + Frame Gen 2x
echo   3. Low Latency : Series S 1080p + DLSS Balanced (No Frame Gen)
echo   4. Preload + 1 : Pre-compile shaders first (eliminates stutter), then play
echo   Q. Quit
echo.
choice /c 1234Q /n /m "Choose 1-4 or Q: "
if errorlevel 5 goto :end
if errorlevel 4 (set "PICK=4") else if errorlevel 3 (set "PICK=3") else if errorlevel 2 (set "PICK=2") else (set "PICK=1")

:run
echo.
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Mode %PICK%

:end
echo.
pause

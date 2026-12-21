@echo off
rem Builds Denuo and starts it. Needs Rust and the Visual Studio C++ build tools (see README.md).
cd /d "%~dp0"
where cargo >nul 2>nul
if errorlevel 1 (
  echo Rust isn't installed yet. See "One-time setup" in README.md.
  pause
  exit /b 1
)
echo Building Denuo (the first time takes a few minutes)...
cargo build --release
if errorlevel 1 (
  echo.
  echo The build failed. Copy the red error text above and send it to Claude.
  pause
  exit /b 1
)
echo.
"target\release\denuo.exe"

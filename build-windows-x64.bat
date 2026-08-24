@echo off
setlocal
cd /d "%~dp0"
where cargo >nul 2>nul || (echo Rust is not installed. Install rustup first.& exit /b 1)
echo Building portable Windows x64 release...
cargo build --release --package plumeimpactor
if errorlevel 1 exit /b %errorlevel%
if not exist dist mkdir dist
copy /Y target\release\plumeimpactor.exe dist\Impactor.exe >nul
if exist target\release\plumeimpactor.pdb copy /Y target\release\plumeimpactor.pdb dist\ >nul
echo.
echo Build complete: dist\Impactor.exe
endlocal

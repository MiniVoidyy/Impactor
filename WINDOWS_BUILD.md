# Portable Windows x64 build

## Local build

Install the stable Rust MSVC toolchain, then run one of:

- `build-windows-x64.bat`
- `powershell -ExecutionPolicy Bypass -File scripts\build-windows-x64.ps1`

The portable executable is copied to `dist\Impactor.exe`.

## GitHub Actions

The workflow `.github/workflows/windows-x64.yml` builds `x86_64-pc-windows-msvc` and uploads `Impactor-Windows-x64-portable.zip` as a workflow artifact.

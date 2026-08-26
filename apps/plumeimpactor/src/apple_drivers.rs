// Automatic Apple Mobile Device (usbmuxd) driver installation for Windows.
// When no usbmuxd service is present (iTunes / Apple Devices not installed),
// we silently trigger an elevated `winget install Apple.iTunes` which bundles
// Apple Mobile Device Support + USB drivers, then wait for it to appear.

#[cfg(target_os = "windows")]
mod imp {
    use std::path::PathBuf;
    use std::process::Command;

    const AMDS_EXE: &str =
        r"C:\Program Files\Common Files\Apple\Mobile Device Support\AppleMobileDeviceService.exe";
    const AMDS_SERVICE: &str = "Apple Mobile Device Service";

    pub fn installed() -> bool {
        PathBuf::from(AMDS_EXE).exists()
    }

    fn notify(body: &str) {
        let _ = notify_rust::Notification::new()
            .summary("Impactor")
            .body(body)
            .show();
    }

    /// Launches an elevated silent install of Apple's driver bundle.
    /// Tries winget first; falls back to opening Apple's iTunes download page.
    pub fn launch_installer() {
        let tmp = std::env::temp_dir().join("impactor_install_apple_drivers.ps1");
        let script = "\
$ErrorActionPreference = 'Stop'\n\
try {\n\
    winget install --id Apple.iTunes -e --silent --accept-package-agreements --accept-source-agreements\n\
    if ($LASTEXITCODE -ne 0) { throw 'winget failed' }\n\
} catch {\n\
    Start-Process 'https://www.apple.com/itunes/download/'\n\
}\n";
        if std::fs::write(&tmp, script).is_err() {
            open_fallback();
            return;
        }

        let launcher = format!(
            "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"",
            tmp.display()
        );

        let result = Command::new("powershell")
            .args(["-NoProfile", "-Command"])
            .arg(format!(
                "Start-Process powershell -Verb RunAs -ArgumentList '{}'",
                launcher.replace('\'', "''")
            ))
            .status();

        match result {
            Ok(_) => {}
            Err(_) => open_fallback(),
        }
    }

    fn open_fallback() {
        let _ = open::that("https://www.apple.com/itunes/download/");
    }

    fn try_start_service() -> bool {
        Command::new("net")
            .args(["start", AMDS_SERVICE])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Waits (polling) until the driver files appear, up to max_wait_secs.
    pub async fn ensure_installed_and_wait(max_wait_secs: u64) -> bool {
        if installed() {
            return true;
        }

        notify("Apple device drivers not found. Installing them now (accept the UAC prompt)...");
        launch_installer();

        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_secs(max_wait_secs);
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            if installed() {
                // Service may need a kick after fresh install
                try_start_service();
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                notify("Apple drivers installed. Connecting to your device...");
                return true;
            }
        }

        notify("Timed out waiting for Apple driver installation. Install iTunes manually and retry.");
        false
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::{ensure_installed_and_wait, installed};

#[cfg(not(target_os = "windows"))]
pub(crate) fn installed() -> bool {
    true
}

#[cfg(not(target_os = "windows"))]
pub(crate) async fn ensure_installed_and_wait(_max_wait_secs: u64) -> bool {
    true
}

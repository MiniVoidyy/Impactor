use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::Utc;
use plume_core::{
    AnisetteConfiguration, CertificateIdentity, MobileProvision, developer::DeveloperSession,
};
use plume_store::{AccountStore, RefreshDevice};
use plume_utils::{Bundle, Device, Signer, SignerMode, SignerOptions};

use crate::defaults::get_data_path;

const DEFAULT_REFRESH_HOURS: u64 = 48;
const MIN_RETRY_DELAY: Duration = Duration::from_secs(5 * 60);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(6 * 60 * 60);

pub type ConnectedDevices = Arc<Mutex<HashMap<String, Device>>>;

struct RefreshGuard {
    udid: String,
    tasks: Arc<Mutex<HashSet<String>>>,
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.remove(&self.udid);
            log::debug!("Released lock for device {}", self.udid);
        }
    }
}

pub struct RefreshDaemon {
    store_path: std::path::PathBuf,
    connected_devices: ConnectedDevices,
    active_tasks: Arc<Mutex<HashSet<String>>>,
}

impl RefreshDaemon {
    pub fn new() -> Self {
        Self {
            store_path: get_data_path().join("accounts.json"),
            connected_devices: Arc::new(Mutex::new(HashMap::new())),
            active_tasks: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn connected_devices(&self) -> ConnectedDevices {
        self.connected_devices.clone()
    }

    pub fn spawn(self) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();

            let Ok(runtime) = runtime else {
                log::error!("Failed to create refresh runtime");
                return;
            };

            // Wake channel: device listener can wake us by updating shared flag via polling.
            // We use adaptive sleep based on pending work.
            loop {
                let had_pending_before = runtime.block_on(async {
                    match self.check_and_refresh().await {
                        Ok(had_pending) => had_pending,
                        Err(e) => {
                            log::error!("Refresh daemon error: {}", e);
                            notify_rust::Notification::new()
                                .summary("Impactor")
                                .body(&format!("Failed to refresh: {}", e))
                                .show()
                                .ok();
                            // On top-level error, assume pending to retry soon
                            true
                        }
                    }
                });

                let check_interval = self.load_check_interval();
                // If there was pending work that couldn't complete (device offline or failure scheduled retry),
                // use a short interval to quickly re-attempt when device connects.
                let sleep_dur = if had_pending_before {
                    std::cmp::min(check_interval, Duration::from_secs(5 * 60))
                } else {
                    check_interval
                };

                log::debug!("Refresh daemon sleeping for {}s", sleep_dur.as_secs());
                thread::sleep(sleep_dur);
            }
        })
    }

    fn load_check_interval(&self) -> Duration {
        AccountStore::load_sync(&Some(self.store_path.clone()))
            .map(|s| s.auto_refresh_check_interval())
            .unwrap_or(Duration::from_secs(30 * 60))
    }

    fn load_refresh_interval(&self) -> chrono::Duration {
        let hours = AccountStore::load_sync(&Some(self.store_path.clone()))
            .map(|s| s.auto_refresh_interval_hours())
            .unwrap_or(DEFAULT_REFRESH_HOURS);
        chrono::Duration::hours(hours as i64)
    }

    /// Returns true if there is pending work that should be retried soon.
    async fn check_and_refresh(&self) -> Result<bool, String> {
        let store = AccountStore::load(&Some(self.store_path.clone()))
            .await
            .map_err(|e| format!("Failed to load account store: {}", e))?;

        if !store.auto_refresh_enabled() {
            log::debug!("Auto-refresh disabled, skipping check");
            return Ok(false);
        }

        let now = Utc::now();
        let mut pending_needs_soon_retry = false;

        for (udid, refresh_device) in store.refreshes() {
            for app in &refresh_device.apps {
                if app.scheduled_refresh <= now {
                    if self.is_busy(udid) {
                        log::info!(
                            "Device {} is already being processed. Will retry soon.",
                            udid
                        );
                        pending_needs_soon_retry = true;
                        continue;
                    }

                    log::info!("App at {:?} needs refresh for device {}", app.path, udid);

                    let device = self
                        .connected_devices
                        .lock()
                        .ok()
                        .and_then(|devices| devices.get(udid).cloned());

                    let Some(device) = device else {
                        log::debug!(
                            "App at {:?} is due for refresh on {}, but no matching connected device was found. Will retry soon.",
                            app.path,
                            udid,
                        );
                        pending_needs_soon_retry = true;
                        continue;
                    };

                    // Attempt refresh with retry logic
                    match self.refresh_app_with_retry(&store, refresh_device, app, &device).await {
                        Ok(()) => {
                            log::info!("Successfully refreshed app at {:?} (with retry wrapper)", app.path);
                        }
                        Err(e) => {
                            log::error!("Error refreshing app {:?}: {} — scheduling retry", app.path, e);
                            // Schedule retry in MIN_RETRY_DELAY without overwriting success schedule
                            if let Err(sched_err) = self.schedule_retry(&store, refresh_device, app, MIN_RETRY_DELAY).await {
                                log::error!("Failed to schedule retry: {}", sched_err);
                            }
                            // Notify user of failure + retry
                            notify_rust::Notification::new()
                                .summary("Impactor")
                                .body(&format!(
                                    "Failed to refresh {} for {}: {}. Retrying in {}m.",
                                    app.name.as_deref().unwrap_or("???"),
                                    &refresh_device.name,
                                    e,
                                    MIN_RETRY_DELAY.as_secs() / 60
                                ))
                                .show()
                                .ok();
                            pending_needs_soon_retry = true;
                        }
                    }
                }
            }
        }

        Ok(pending_needs_soon_retry)
    }

    fn is_busy(&self, udid: &str) -> bool {
        self.active_tasks
            .lock()
            .map(|t| t.contains(udid))
            .unwrap_or(false)
    }

    /// Wrapper that retries the whole refresh up to 3 times with backoff for transient errors.
    async fn refresh_app_with_retry(
        &self,
        store: &AccountStore,
        refresh_device: &RefreshDevice,
        app: &plume_store::RefreshApp,
        device: &Device,
    ) -> Result<(), String> {
        const MAX_ATTEMPTS: u32 = 3;
        let mut last_err = String::new();
        for attempt in 1..=MAX_ATTEMPTS {
            match self.refresh_app(store, refresh_device, app, device).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = e.clone();
                    // Don't retry on certain fatal errors
                    if e.contains("No teams available") || e.contains("Account") && e.contains("not found") {
                        return Err(e);
                    }
                    if attempt < MAX_ATTEMPTS {
                        let backoff = Duration::from_secs(10 * attempt as u64 * attempt as u64);
                        log::warn!("Refresh attempt {}/{} failed: {}. Retrying in {}s...", attempt, MAX_ATTEMPTS, e, backoff.as_secs());
                        tokio::time::sleep(backoff).await;
                    }
                }
            }
        }
        Err(last_err)
    }

    async fn schedule_retry(
        &self,
        store: &AccountStore,
        refresh_device: &RefreshDevice,
        app: &plume_store::RefreshApp,
        delay: Duration,
    ) -> Result<(), String> {
        let mut store_clone = store.clone();
        let mut updated_device = refresh_device.clone();
        // Use chrono duration
        let retry_time = Utc::now() + chrono::Duration::seconds(delay.as_secs() as i64);
        // Cap retry not to exceed soon interval, but ensure it is in future
        if let Some(existing_app) = updated_device.apps.iter_mut().find(|a| a.path == app.path) {
            // Only move forward if retry is earlier than scheduled (which is now overdue), so always set to retry_time
            existing_app.scheduled_refresh = retry_time;
        } else {
            return Ok(());
        }
        store_clone
            .add_or_update_refresh_device_sync(updated_device)
            .map_err(|e| format!("Failed to schedule retry: {}", e))?;
        log::info!("Scheduled retry for {:?} at {}", app.path, retry_time);
        Ok(())
    }

    pub async fn refresh_app(
        &self,
        store: &AccountStore,
        refresh_device: &RefreshDevice,
        app: &plume_store::RefreshApp,
        device: &Device,
    ) -> Result<(), String> {
        // Try to acquire the lock for this UDID.
        {
            let mut tasks = self
                .active_tasks
                .lock()
                .map_err(|_| "Failed to lock task registry")?;
            if tasks.contains(&device.udid) {
                log::warn!(
                    "Refresh already in progress for {}. Aborting duplicate.",
                    device.udid
                );
                return Ok(());
            }
            tasks.insert(device.udid.clone());
        }

        // lock is released when this function returns
        let _guard = RefreshGuard {
            udid: device.udid.clone(),
            tasks: self.active_tasks.clone(),
        };

        log::info!("Starting refresh for app at {:?}", app.path);

        notify_rust::Notification::new()
            .summary("Impactor")
            .body(&format!(
                "Started refreshing {} for {}",
                app.name.as_deref().unwrap_or("???"),
                &refresh_device.name
            ))
            .show()
            .ok();

        let account = store
            .get_account(&refresh_device.account)
            .ok_or_else(|| format!("Account {} not found", refresh_device.account))?;

        let session = DeveloperSession::new(
            account.adsid().clone(),
            account.xcode_gs_token().clone(),
            AnisetteConfiguration::default().set_configuration_path(get_data_path()),
        )
        .await
        .map_err(|e| format!("Failed to create session: {}", e))?;

        let teams_response = session
            .qh_list_teams()
            .await
            .map_err(|e| format!("Failed to list teams: {}", e))?;

        if teams_response.teams.is_empty() {
            return Err("No teams available for this account".to_string());
        }

        let team_id = if account.team_id().is_empty() {
            &teams_response.teams[0].team_id
        } else {
            account.team_id()
        };

        // Verify team still valid
        if !account.team_id().is_empty() && !teams_response.teams.iter().any(|t| t.team_id == *team_id) {
            return Err(format!("Stored team ID '{}' not found. Please update team in Settings.", team_id));
        }

        let identity_is_new = {
            let mut on_certificate_reset = crate::certificate_reset::confirm;
            let identity = CertificateIdentity::new_with_session(
                &session,
                get_data_path(),
                None,
                team_id,
                false,
                Some(&mut on_certificate_reset),
            )
            .await
            .map_err(|e| format!("Failed to create identity: {}", e))?;
            identity.new
        };

        // Confirm bundle still exists on disk; if missing, mark as failed but reschedule retry won't help - warn
        if !app.path.exists() {
            return Err(format!("App path {:?} no longer exists", app.path));
        }

        let is_installed = if let Some(bundle_id) = app.bundle_id.as_deref() {
            // Retry is_app_installed as it can transiently fail
            let mut last_err = None;
            let mut installed = false;
            for _ in 0..2 {
                match device.is_app_installed(bundle_id).await {
                    Ok(v) => { installed = v; last_err = None; break; }
                    Err(e) => { last_err = Some(e.to_string()); tokio::time::sleep(Duration::from_secs(2)).await; }
                }
            }
            if let Some(e) = last_err {
                return Err(format!("Failed to check if app is installed: {}", e));
            }
            installed
        } else {
            false
        };

        // Determine if we need to reinstall:
        // - Mac devices always need reinstalling
        // - If the identity is new, we need to reinstall
        // - If the app is not installed, we need to reinstall
        // - If the app is installed and identity is not new, we can just update profiles
        let needs_reinstall = device.is_mac || identity_is_new || !is_installed;

        if needs_reinstall {
            self.resign_and_reinstall_with_retry(app, device, &session, team_id)
                .await?;
        } else {
            log::info!(
                "Certificate exists and app is installed, updating provisioning profiles..."
            );
            self.update_provisioning_profiles_with_retry(app, device, &session, team_id)
                .await?;
        }

        self.update_refresh_schedule(store, refresh_device, app)
            .await?;

        log::info!("Successfully refreshed app at {:?}", app.path);

        notify_rust::Notification::new()
            .summary("Impactor")
            .body(&format!(
                "Successfully refreshed {} for {}",
                app.name.as_deref().unwrap_or("???"),
                &refresh_device.name
            ))
            .show()
            .ok();

        Ok(())
    }

    async fn resign_and_reinstall_with_retry(
        &self,
        app: &plume_store::RefreshApp,
        device: &Device,
        session: &DeveloperSession,
        team_id: &str,
    ) -> Result<(), String> {
        const ATTEMPTS: u32 = 2;
        let mut last_err = String::new();
        for attempt in 1..=ATTEMPTS {
            match self.resign_and_reinstall(app, device, session, team_id).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = e;
                    if attempt < ATTEMPTS {
                        log::warn!("resign_and_reinstall attempt {}/{} failed, retrying...", attempt, ATTEMPTS);
                        tokio::time::sleep(Duration::from_secs(5 * attempt as u64)).await;
                    }
                }
            }
        }
        Err(last_err)
    }

    async fn update_provisioning_profiles_with_retry(
        &self,
        app: &plume_store::RefreshApp,
        device: &Device,
        session: &DeveloperSession,
        team_id: &str,
    ) -> Result<(), String> {
        const ATTEMPTS: u32 = 2;
        let mut last_err = String::new();
        for attempt in 1..=ATTEMPTS {
            match self.update_provisioning_profiles(app, device, session, team_id).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = e;
                    if attempt < ATTEMPTS {
                        log::warn!("update_provisioning_profiles attempt {}/{} failed, retrying...", attempt, ATTEMPTS);
                        tokio::time::sleep(Duration::from_secs(5 * attempt as u64)).await;
                    }
                }
            }
        }
        Err(last_err)
    }

    async fn resign_and_reinstall(
        &self,
        app: &plume_store::RefreshApp,
        device: &Device,
        session: &DeveloperSession,
        team_id: &str,
    ) -> Result<(), String> {
        let team_id_string = team_id.to_string();
        session
            .qh_ensure_device(&team_id_string, &device.name, &device.udid)
            .await
            .map_err(|e| format!("Failed to ensure device: {}", e))?;

        let bundle =
            Bundle::new(app.path.clone()).map_err(|e| format!("Failed to create bundle: {}", e))?;

        let options = SignerOptions {
            mode: SignerMode::Pem,
            ..Default::default()
        };

        let team_id_string = team_id.to_string();
        let mut on_certificate_reset = crate::certificate_reset::confirm;
        let signing_identity = CertificateIdentity::new_with_session(
            session,
            get_data_path(),
            None,
            &team_id_string,
            false,
            Some(&mut on_certificate_reset),
        )
        .await
        .map_err(|e| format!("Failed to create signing identity: {}", e))?;

        let mut signer = Signer::new(Some(signing_identity), options);

        signer
            .register_bundle(&bundle, session, &team_id.to_string(), true)
            .await
            .map_err(|e| format!("Failed to register bundle: {}", e))?;

        signer
            .sign_bundle(&bundle)
            .await
            .map_err(|e| format!("Failed to sign bundle: {}", e))?;

        if !device.is_mac {
            device
                .install_app(&app.path, |_| async {})
                .await
                .map_err(|e| format!("Failed to install app: {}", e))?;
            // Verify install succeeded
            if let Some(bundle_id) = &app.bundle_id {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let installed = device.is_app_installed(bundle_id).await.unwrap_or(true);
                if !installed {
                    return Err("App install verification failed: app not found after install".to_string());
                }
            }
        } else {
            plume_utils::install_app_mac(&app.path)
                .await
                .map_err(|e| format!("Failed to install app on Mac: {}", e))?;
        }

        Ok(())
    }

    async fn update_provisioning_profiles(
        &self,
        app: &plume_store::RefreshApp,
        device: &Device,
        session: &DeveloperSession,
        team_id: &str,
    ) -> Result<(), String> {
        let bundle =
            Bundle::new(app.path.clone()).map_err(|e| format!("Failed to create bundle: {}", e))?;

        let options = SignerOptions {
            mode: SignerMode::Pem,
            ..Default::default()
        };

        let mut signer = Signer::new(None, options);

        signer
            .register_bundle(&bundle, session, &team_id.to_string(), true)
            .await
            .map_err(|e| format!("Failed to register bundle: {}", e))?;

        let mut last_err: Option<String> = None;
        let mut success_count = 0;
        for provision in &signer.provisioning_files {
            // Retry each profile install
            let mut ok = false;
            for _ in 0..2 {
                match device.install_profile(provision).await {
                    Ok(()) => { ok = true; break; }
                    Err(e) => { last_err = Some(format!("Failed to install profile: {}", e)); tokio::time::sleep(Duration::from_secs(2)).await; }
                }
            }
            if ok { success_count += 1; }
        }
        if success_count == 0 && !signer.provisioning_files.is_empty() {
            return Err(last_err.unwrap_or_else(|| "Failed to install provisioning profiles".to_string()));
        }

        Ok(())
    }

    async fn update_refresh_schedule(
        &self,
        store: &AccountStore,
        refresh_device: &RefreshDevice,
        app: &plume_store::RefreshApp,
    ) -> Result<(), String> {
        let embedded_prov_path = app.path.join("embedded.mobileprovision");
        if !embedded_prov_path.exists() {
            // Fallback: schedule based on interval only
            let interval = self.load_refresh_interval();
            let scheduled_refresh = Utc::now() + interval;
            return self.save_schedule(store, refresh_device, app, scheduled_refresh).await;
        }

        let provision = MobileProvision::load_with_path(&embedded_prov_path)
            .map_err(|e| format!("Failed to load mobile provision: {}", e))?;

        let expiration_date = provision.expiration_date().clone();
        let expiration_dt = expiration_date
            .to_xml_format()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap_or_else(|_| Utc::now() + chrono::Duration::days(7));

        let interval = self.load_refresh_interval();
        // Refresh well before expiry: interval, but cap to 12h before expiry
        let expiry_with_margin = expiration_dt - chrono::Duration::hours(12);
        let interval_based = Utc::now() + interval;
        let scheduled_refresh = std::cmp::min(expiry_with_margin, interval_based);
        // Ensure scheduled is in future, at least 1 hour from now
        let scheduled_refresh = if scheduled_refresh <= Utc::now() {
            Utc::now() + chrono::Duration::hours(1)
        } else {
            scheduled_refresh
        };

        // Also ensure we don't schedule after expiry
        let scheduled_refresh = std::cmp::min(scheduled_refresh, expiry_with_margin);

        self.save_schedule(store, refresh_device, app, scheduled_refresh).await
    }

    async fn save_schedule(
        &self,
        store: &AccountStore,
        refresh_device: &RefreshDevice,
        app: &plume_store::RefreshApp,
        scheduled_refresh: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        let mut store_clone = store.clone();
        let mut updated_device = refresh_device.clone();

        if let Some(existing_app) = updated_device.apps.iter_mut().find(|a| a.path == app.path) {
            existing_app.scheduled_refresh = scheduled_refresh;
        } else {
            // Should not happen, but handle
            return Ok(());
        }

        store_clone
            .add_or_update_refresh_device_sync(updated_device)
            .map_err(|e| format!("Failed to update refresh schedule: {}", e))?;

        log::info!("Next refresh scheduled for: {}", scheduled_refresh);

        Ok(())
    }

    // Unused but kept for compatibility: adaptive retry helper
    #[allow(dead_code)]
    fn retry_delay(attempt: u32) -> Duration {
        let base = 30 * 60; // 30 minutes
        let delay = base * (1u64 << attempt.min(4));
        Duration::from_secs(delay.min(MAX_RETRY_DELAY.as_secs()).max(MIN_RETRY_DELAY.as_secs()))
    }
}

pub fn spawn_refresh_daemon() -> (thread::JoinHandle<()>, ConnectedDevices) {
    let daemon = RefreshDaemon::new();
    let devices = daemon.connected_devices();
    let handle = daemon.spawn();
    (handle, devices)
}

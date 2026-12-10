use serde::{Deserialize, Serialize};
/// Tauri IPC commands — callable from the frontend via invoke().
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Manager, State};

use base64::Engine;
use fenix_hub_core::content::{ContentData, ContentItem};
use fenix_hub_core::identity::GroupIdentity;
use fenix_hub_core::protocol::Announcement;
use fenix_hub_core::server::{start_content_server, ContentStore};
use fenix_hub_daemon::mdns::{announce_content, announce_content_gone, unannounce_content};

use crate::discovery;
use crate::persist::{self, DeviceType};
use crate::publish_guard::{self, wait_for_stop};
use crate::state::HubState;
use crate::temp_store;
use crate::windowing;

const MAX_ANNOUNCEMENT_BYTES: usize = 1000;
const MAX_ANNOUNCEMENT_FILE_NAME_CHARS: usize = 80;
const MIN_ANNOUNCEMENT_PREVIEW_CHARS: usize = 24;
/// How long the end-of-emission tombstone stays on the wire before retracting.
const GONE_TOMBSTONE_LIFETIME: Duration = Duration::from_secs(3);
/// Download attempts for one peer payload before reporting a clear error.
const PEER_PULL_ATTEMPTS: u8 = 2;
const PEER_PULL_RETRY_DELAY: Duration = Duration::from_millis(250);
/// Error prefix the frontend translates: the peer copy did not arrive whole.
const PEER_INCOMPLETE_TRANSFER_PREFIX: &str = "incomplete-transfer";
const RECEIVED_CACHE_MAX_FILES: usize = 25;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

// ── Identity ──────────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct IdentityInfo {
    pub device_name: String,
    pub group_id: String,
    pub configured: bool,
    /// Cosmetic device type shown in the hub header (desktop/laptop/phone/tablet/server).
    pub device_type: String,
}

#[tauri::command]
pub async fn get_identity(state: State<'_, HubState>) -> Result<IdentityInfo, String> {
    let id = state.identity.read().await;
    let device_type = format!("{:?}", *state.device_type.read().await).to_lowercase();
    match id.as_ref() {
        Some(identity) => Ok(IdentityInfo {
            device_name: identity.device_name.clone(),
            group_id: identity.group_id(),
            configured: true,
            device_type,
        }),
        None => Ok(IdentityInfo {
            device_name: String::new(),
            group_id: String::new(),
            configured: false,
            device_type,
        }),
    }
}

#[derive(Deserialize)]
pub struct SetupIdentityArgs {
    /// None means "keep existing key, only update device_name"
    pub passphrase: Option<String>,
    pub device_name: String,
    /// Cosmetic device type. None = keep existing or use default.
    pub device_type: Option<String>,
}

#[tauri::command]
pub async fn setup_identity(
    args: SetupIdentityArgs,
    app: AppHandle,
    state: State<'_, HubState>,
) -> Result<IdentityInfo, String> {
    let had_identity = state.identity.read().await.is_some();
    let trimmed_name = args.device_name.trim();
    if trimmed_name.is_empty() {
        return Err("Device name is required".to_string());
    }

    let identity = if let Some(ref pass) = args.passphrase {
        GroupIdentity::from_passphrase(pass, trimmed_name).map_err(|e| e.to_string())?
    } else {
        // No new passphrase — keep existing group key, just rename device
        let existing = state
            .identity
            .read()
            .await
            .clone()
            .ok_or("No existing identity to update")?;
        GroupIdentity::from_key_hex(&existing.key_hex(), trimmed_name).map_err(|e| e.to_string())?
    };
    let identity = Arc::new(identity);

    // Resolve device_type: use provided value, fall back to existing, then default.
    let fallback_type = state.device_type.read().await.clone();
    let device_type = parse_device_type(args.device_type.as_deref(), &fallback_type);

    // Persist derived key to disk (passphrase never saved)
    persist::save(&identity, &device_type).map_err(|e| e.to_string())?;

    // Start discovery only on first-time setup to avoid duplicate discovery loops.
    if !had_identity {
        discovery::start(
            app,
            state.mdns.clone(),
            identity.clone(),
            state.peer_content.clone(),
        );
    }

    *state.device_type.write().await = device_type;
    *state.identity.write().await = Some(identity);
    get_identity(state).await
}

#[derive(Serialize)]
pub struct UpdateIdentityResult {
    pub identity: IdentityInfo,
    pub group_changed: bool,
    pub requires_restart: bool,
}

#[tauri::command]
pub async fn update_identity(
    args: SetupIdentityArgs,
    state: State<'_, HubState>,
) -> Result<UpdateIdentityResult, String> {
    let existing = state
        .identity
        .read()
        .await
        .clone()
        .ok_or("Identity not configured")?;
    let previous_group_id = existing.group_id();

    let trimmed_name = args.device_name.trim();
    if trimmed_name.is_empty() {
        return Err("Device name is required".to_string());
    }

    let next_identity = if let Some(passphrase) = args.passphrase.as_deref() {
        let passphrase = passphrase.trim();
        if passphrase.is_empty() {
            return Err("Passphrase cannot be empty".to_string());
        }
        GroupIdentity::from_passphrase(passphrase, trimmed_name).map_err(|e| e.to_string())?
    } else {
        GroupIdentity::from_key_hex(&existing.key_hex(), trimmed_name).map_err(|e| e.to_string())?
    };

    let fallback_type = state.device_type.read().await.clone();
    let device_type = parse_device_type(args.device_type.as_deref(), &fallback_type);
    let group_changed = next_identity.group_id() != previous_group_id;

    persist::save(&next_identity, &device_type).map_err(|e| e.to_string())?;
    *state.identity.write().await = Some(Arc::new(next_identity));
    *state.device_type.write().await = device_type;

    // Existing live announcements carry old identity metadata. Stop active sharing
    // so the next publish starts with the new identity state.
    stop_active_shares(&state).await;
    state.peer_content.write().await.clear();

    let identity = get_identity(state).await?;
    Ok(UpdateIdentityResult {
        identity,
        group_changed,
        requires_restart: group_changed,
    })
}

#[tauri::command]
pub async fn delete_identity_only(state: State<'_, HubState>) -> Result<(), String> {
    stop_active_shares(&state).await;

    *state.identity.write().await = None;
    *state.device_type.write().await = DeviceType::Desktop;
    state.peer_content.write().await.clear();

    persist::delete_identity_file().map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Deserialize)]
pub struct SaveProfileArgs {
    pub name: String,
    #[serde(default)]
    pub make_active: bool,
}

#[derive(Deserialize)]
pub struct ProfileNameArgs {
    pub name: String,
}

#[derive(Serialize)]
pub struct ProfilesPayload {
    pub profiles: Vec<persist::IdentityProfileInfo>,
}

#[tauri::command]
pub async fn list_identity_profiles() -> Result<ProfilesPayload, String> {
    let profiles = persist::list_profiles().map_err(|e| e.to_string())?;
    Ok(ProfilesPayload { profiles })
}

#[tauri::command]
pub async fn save_current_identity_profile(
    args: SaveProfileArgs,
    state: State<'_, HubState>,
) -> Result<ProfilesPayload, String> {
    let identity = state
        .identity
        .read()
        .await
        .clone()
        .ok_or("Identity not configured")?;
    let device_type = state.device_type.read().await.clone();

    persist::save_profile(&args.name, &identity, &device_type, args.make_active)
        .map_err(|e| e.to_string())?;
    list_identity_profiles().await
}

#[tauri::command]
pub async fn activate_identity_profile(
    args: ProfileNameArgs,
    state: State<'_, HubState>,
) -> Result<UpdateIdentityResult, String> {
    let Some((identity, device_type)) =
        persist::activate_profile(&args.name).map_err(|e| e.to_string())?
    else {
        return Err("Profile not found".to_string());
    };

    let current_group = state
        .identity
        .read()
        .await
        .as_ref()
        .map(|id| id.group_id())
        .unwrap_or_default();
    let next_group = identity.group_id();

    *state.identity.write().await = Some(Arc::new(identity));
    *state.device_type.write().await = device_type;

    stop_active_shares(&state).await;
    state.peer_content.write().await.clear();

    let identity = get_identity(state).await?;
    let group_changed = !current_group.is_empty() && current_group != next_group;

    Ok(UpdateIdentityResult {
        identity,
        group_changed,
        // Profile switching changes cryptographic context; keep this explicit.
        requires_restart: true,
    })
}

#[tauri::command]
pub async fn delete_identity_profile(args: ProfileNameArgs) -> Result<ProfilesPayload, String> {
    persist::remove_profile(&args.name).map_err(|e| e.to_string())?;
    list_identity_profiles().await
}

#[derive(Serialize)]
pub struct TransportRadioDetails {
    pub supported: bool,
    pub enabled: bool,
    pub permissions_ready: bool,
    pub adapters: Vec<String>,
    pub last_error: Option<String>,
}

#[derive(Serialize)]
pub struct TransportCapabilities {
    pub lan: bool,
    pub lan_ip: Option<String>,
    pub airdrop_ready: bool,
    pub flow: String,
    pub ble: TransportRadioDetails,
    pub wifi_direct: TransportRadioDetails,
    pub ble_peers: Vec<String>,
    pub wifi_direct_peers: Vec<String>,
    pub handoff_candidates: Vec<String>,
}

#[tauri::command(async)]
pub fn get_transport_capabilities() -> TransportCapabilities {
    let lan_ip = crate::network::local_ipv4();
    let ble = ble_transport_details();
    let wifi_direct = wifi_direct_transport_details();
    let airdrop_ready =
        ble.supported && ble.enabled && wifi_direct.supported && wifi_direct.enabled;

    TransportCapabilities {
        lan: lan_ip.is_some(),
        lan_ip: lan_ip.map(|ip| ip.to_string()),
        airdrop_ready,
        flow: "ble_discovery_then_wifi_direct_transfer".to_string(),
        ble,
        wifi_direct,
        ble_peers: vec![],
        wifi_direct_peers: vec![],
        handoff_candidates: vec![],
    }
}

#[tauri::command(async)]
pub fn get_transport_hardware() -> TransportCapabilities {
    get_transport_capabilities()
}

fn parse_device_type(raw: Option<&str>, fallback: &DeviceType) -> DeviceType {
    match raw {
        Some("laptop") => DeviceType::Laptop,
        Some("phone") => DeviceType::Phone,
        Some("tablet") => DeviceType::Tablet,
        Some("server") => DeviceType::Server,
        Some("desktop") => DeviceType::Desktop,
        Some(_) => DeviceType::Desktop,
        None => fallback.clone(),
    }
}

/// Stops one announcement for good: publishes the explicit end-of-emission
/// tombstone (so peers drop the card at once) and then removes the live record.
///
/// The mDNS goodbye alone is not enough: a single lost multicast packet leaves
/// the card on every peer until the cache expires, which is what made the UI
/// keep showing content that was no longer being emitted.
pub(crate) async fn end_announcement(state: &HubState, rec: crate::state::AnnouncementRecord) {
    end_announcement_with(&state.mdns, rec).await
}

async fn end_announcement_with(
    mdns: &mdns_sd::ServiceDaemon,
    rec: crate::state::AnnouncementRecord,
) {
    if let std::net::IpAddr::V4(ipv4) = rec.local_ip {
        match announce_content_gone(mdns, &rec.announcement, ipv4) {
            Ok(tombstone) => {
                // Keep the tombstone on the wire long enough for peers to
                // resolve it, then retract it so it does not linger.
                let mdns = mdns.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(GONE_TOMBSTONE_LIFETIME).await;
                    if let Err(error) = unannounce_content(&mdns, &tombstone) {
                        tracing::debug!("Failed to retract tombstone {}: {}", tombstone, error);
                    }
                });
            }
            Err(error) => tracing::warn!(
                "Failed to announce end of emission for {}: {}",
                rec.announcement.content_id,
                error
            ),
        }
    }

    if let Err(error) = unannounce_content(mdns, &rec.instance_name) {
        tracing::warn!(
            "Failed to unannounce {}: {}",
            rec.announcement.content_id,
            error
        );
    }
}

async fn stop_active_shares(state: &HubState) {
    stop_server_guard(state).await;

    let announcements: Vec<_> = state.active_announcements.write().await.drain().collect();
    for (_, rec) in announcements {
        end_announcement(state, rec).await;
    }

    if let Some(tx) = state.server_shutdown.write().await.take() {
        let _ = tx.send(());
    }
    *state.server_port.write().await = None;
}

/// Watches the 5-minute window and the LAN address while content is published.
///
/// On stop it tears the server down and emits `publish-ended` so the UI leaves
/// the "live" state — the reason is part of the payload, so each platform can
/// show its own message.
async fn start_server_guard(state: &HubState, app: AppHandle) {
    // The window starts with the first published item and is NOT extended by
    // later publishes, exactly like the Android guard (measured from the
    // oldest `publishedAt`). Restarting the clock on every publish would let a
    // forgotten hub stay live forever.
    if let Some(task) = state.server_guard_task.read().await.as_ref() {
        if !task.is_finished() {
            tracing::debug!("Publish guard already running: keeping the original window");
            return;
        }
    }
    stop_server_guard(state).await;

    let Some(initial_ip) = local_ipv4().map(std::net::IpAddr::V4) else {
        tracing::warn!("Server guard disabled: unable to determine initial LAN IP");
        return;
    };

    let active_announcements = state.active_announcements.clone();
    let server_shutdown = state.server_shutdown.clone();
    let server_port = state.server_port.clone();
    let mdns = state.mdns.clone();

    let (guard_tx, guard_rx) = tokio::sync::oneshot::channel::<()>();
    *state.server_guard_shutdown.write().await = Some(guard_tx);

    let guard_app = app.clone();
    let guard_task = tokio::spawn(async move {
        let outcome = wait_for_stop(
            initial_ip,
            publish_guard::MAX_PUBLISH_LIFETIME,
            publish_guard::GUARD_POLL_INTERVAL,
            || local_ipv4().map(std::net::IpAddr::V4),
            guard_rx,
        )
        .await;

        let publish_guard::GuardOutcome::Stop(reason) = outcome else {
            return;
        };

        tracing::warn!(
            "Stopping active shares: {} (started at {:?})",
            reason.as_str(),
            initial_ip
        );

        let stopped: Vec<_> = active_announcements.write().await.drain().collect();
        let content_ids: Vec<String> = stopped
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        for (_, rec) in stopped {
            end_announcement_with(&mdns, rec).await;
        }

        if let Some(tx) = server_shutdown.write().await.take() {
            let _ = tx.send(());
        }
        *server_port.write().await = None;

        let payload = crate::publish_guard::PublishEndedPayload {
            content_ids,
            reason: reason.as_str().to_string(),
        };
        if let Some(win) = guard_app.get_webview_window("hub") {
            if let Err(error) = win.emit("publish-ended", &payload) {
                tracing::error!("failed to emit publish-ended: {error}");
            }
        } else {
            let _ = guard_app.emit("publish-ended", &payload);
        }
    });

    *state.server_guard_task.write().await = Some(guard_task);
}

async fn stop_server_guard(state: &HubState) {
    if let Some(tx) = state.server_guard_shutdown.write().await.take() {
        let _ = tx.send(());
    }
    if let Some(task) = state.server_guard_task.write().await.take() {
        task.abort();
    }
}

async fn stop_content_server_if_idle(state: &HubState) {
    if !state.active_announcements.read().await.is_empty() {
        return;
    }

    stop_server_guard(state).await;
    if let Some(tx) = state.server_shutdown.write().await.take() {
        let _ = tx.send(());
    }
    *state.server_port.write().await = None;
}

#[cfg(target_os = "windows")]
fn ble_transport_details() -> TransportRadioDetails {
    let (adapters, error) = windows_script_lines(
        "Get-PnpDevice -Class Bluetooth -Status OK -ErrorAction SilentlyContinue | Select-Object -ExpandProperty FriendlyName",
    );
    let supported = !adapters.is_empty();

    TransportRadioDetails {
        supported,
        enabled: supported,
        permissions_ready: true,
        adapters,
        last_error: error,
    }
}

#[cfg(not(target_os = "windows"))]
fn ble_transport_details() -> TransportRadioDetails {
    let mut adapters = linux_bluetooth_adapters();
    let mut last_error = None;

    if adapters.is_empty() && command_exists("bluetoothctl") {
        match run_command_lines("bluetoothctl", &["list"]) {
            Some(lines) => {
                adapters = parse_bluetoothctl_controller_names(&lines);
            }
            None => {
                last_error = Some("failed_to_query_bluetoothctl_list".to_string());
            }
        }
    }

    let supported = !adapters.is_empty() || command_exists("bluetoothctl");
    let enabled = if command_exists("bluetoothctl") {
        run_command_lines("bluetoothctl", &["show"])
            .map(|lines| {
                lines
                    .iter()
                    .any(|line| line.trim().eq_ignore_ascii_case("Powered: yes"))
            })
            .unwrap_or(!adapters.is_empty())
    } else {
        !adapters.is_empty()
    };

    TransportRadioDetails {
        supported,
        enabled,
        permissions_ready: true,
        adapters,
        last_error,
    }
}

#[cfg(target_os = "windows")]
fn wifi_direct_transport_details() -> TransportRadioDetails {
    let (all_adapters, error_all) = windows_script_lines(
        "Get-NetAdapter -Physical -ErrorAction SilentlyContinue | Where-Object { $_.NdisPhysicalMedium -eq 'WirelessLan' } | Select-Object -ExpandProperty Name",
    );
    let (active_adapters, error_active) = windows_script_lines(
        "Get-NetAdapter -Physical -ErrorAction SilentlyContinue | Where-Object { $_.NdisPhysicalMedium -eq 'WirelessLan' -and $_.Status -eq 'Up' } | Select-Object -ExpandProperty Name",
    );

    let supported = !all_adapters.is_empty();
    let enabled = !active_adapters.is_empty();

    TransportRadioDetails {
        supported,
        enabled,
        permissions_ready: true,
        adapters: if enabled {
            active_adapters
        } else {
            all_adapters
        },
        last_error: error_all.or(error_active),
    }
}

#[cfg(not(target_os = "windows"))]
fn wifi_direct_transport_details() -> TransportRadioDetails {
    let adapters = linux_wireless_ifaces();
    let mut last_error = None;

    let iw_p2p_supported = if command_exists("iw") {
        match run_command_lines("iw", &["list"]) {
            Some(lines) => lines.iter().any(|line| {
                line.contains("P2P-client")
                    || line.contains("P2P-GO")
                    || line.contains("P2P-device")
            }),
            None => {
                last_error = Some("failed_to_query_iw_list".to_string());
                false
            }
        }
    } else {
        false
    };

    let supported = iw_p2p_supported || (!adapters.is_empty() && command_exists("wpa_cli"));
    let enabled = !adapters.is_empty();

    TransportRadioDetails {
        supported,
        enabled,
        permissions_ready: true,
        adapters,
        last_error,
    }
}

#[cfg(target_os = "windows")]
fn windows_script_lines(script: &str) -> (Vec<String>, Option<String>) {
    let mut command = std::process::Command::new("powershell");
    command.creation_flags(CREATE_NO_WINDOW).args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);

    let output = match command.output() {
        Ok(output) => output,
        Err(error) => return (Vec::new(), Some(error.to_string())),
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return (
            Vec::new(),
            Some(if stderr.is_empty() {
                "windows_script_failed".to_string()
            } else {
                stderr
            }),
        );
    }

    let lines = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();

    (lines, None)
}

#[cfg(not(target_os = "windows"))]
fn linux_bluetooth_adapters() -> Vec<String> {
    std::fs::read_dir("/sys/class/bluetooth")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(ToOwned::to_owned))
        .filter(|name| name.starts_with("hci"))
        .collect()
}

#[cfg(not(target_os = "windows"))]
fn linux_wireless_ifaces() -> Vec<String> {
    std::fs::read_dir("/sys/class/net")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("wireless").exists())
        .filter_map(|entry| entry.file_name().to_str().map(ToOwned::to_owned))
        .collect()
}

#[cfg(not(target_os = "windows"))]
fn run_command_lines(command: &str, args: &[&str]) -> Option<Vec<String>> {
    let output = std::process::Command::new(command)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
    )
}

#[cfg(not(target_os = "windows"))]
fn parse_bluetoothctl_controller_names(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("Controller "))
        .filter_map(|rest| rest.split_once(' '))
        .map(|(_, name)| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

#[cfg(not(target_os = "windows"))]
fn command_exists(command: &str) -> bool {
    std::process::Command::new("which")
        .arg(command)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

// ── Local content management ──────────────────────────────────────────────────

#[derive(Serialize)]
pub struct ContentItemDto {
    pub id: String,
    pub content_type: String,
    pub preview: String,
    pub size_bytes: u64,
    pub created_at: u64,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub transfer_path: Option<String>,
    /// Full text content — only set for text items (used by drag & clipboard)
    pub data_text: Option<String>,
    pub is_published: bool,
}

impl From<&ContentItem> for ContentItemDto {
    fn from(item: &ContentItem) -> Self {
        content_item_dto(item, false)
    }
}

fn content_item_dto(item: &ContentItem, is_published: bool) -> ContentItemDto {
    ContentItemDto {
        id: item.id.clone(),
        content_type: format!("{:?}", item.content_type).to_lowercase(),
        preview: item.preview.clone(),
        size_bytes: item.size_bytes,
        created_at: item.created_at,
        file_name: item.file_name.clone(),
        mime_type: item.mime_type.clone(),
        transfer_path: transfer_path(item),
        data_text: match &item.data {
            ContentData::Text(t) => Some(t.clone()),
            _ => None,
        },
        is_published,
    }
}

#[tauri::command]
pub async fn get_local_content(state: State<'_, HubState>) -> Result<Vec<ContentItemDto>, String> {
    let content = state.local_content.read().await;
    let active = state.active_announcements.read().await;
    let mut items: Vec<ContentItemDto> = content
        .values()
        .map(|item| content_item_dto(item, active.contains_key(&item.id)))
        .collect();
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(items)
}

#[tauri::command]
pub async fn add_text_content(
    text: String,
    state: State<'_, HubState>,
) -> Result<ContentItemDto, String> {
    add_text_content_inner(text, &state).await
}

async fn add_text_content_inner(
    text: String,
    state: &State<'_, HubState>,
) -> Result<ContentItemDto, String> {
    // Deduplicate: return existing item if identical text is already in the hub
    {
        let content = state.local_content.read().await;
        for existing in content.values() {
            if let ContentData::Text(ref t) = existing.data {
                if t == &text {
                    return Ok(ContentItemDto::from(existing));
                }
            }
        }
    }
    let item = ContentItem::from_text(text);
    if let ContentData::Text(ref t) = item.data {
        temp_store::write_text_content(&item.id, t).ok();
    }
    temp_store::write_item_meta(&item, "text").ok();
    let dto = ContentItemDto::from(&item);
    state
        .local_content
        .write()
        .await
        .insert(item.id.clone(), item);
    evict_fifo(state).await;
    Ok(dto)
}

#[derive(Deserialize)]
pub struct AddBinaryContentArgs {
    pub file_name: String,
    pub mime_type: Option<String>,
    pub bytes_base64: String,
    pub preview: Option<String>,
}

#[tauri::command]
pub async fn add_binary_content(
    args: AddBinaryContentArgs,
    state: State<'_, HubState>,
) -> Result<ContentItemDto, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(args.bytes_base64)
        .map_err(|e| e.to_string())?;
    let content_type = match args.mime_type.as_deref() {
        Some(mime) if mime.starts_with("image/") => fenix_hub_core::content::ContentType::Image,
        _ => fenix_hub_core::content::ContentType::File,
    };
    let item = create_temp_binary_item(
        bytes,
        content_type,
        Some(args.file_name),
        args.mime_type,
        args.preview,
    )
    .map_err(|e| e.to_string())?;
    temp_store::write_item_meta(&item, "bytes").ok();
    let dto = ContentItemDto::from(&item);
    state
        .local_content
        .write()
        .await
        .insert(item.id.clone(), item);
    evict_fifo(&state).await;
    Ok(dto)
}

#[tauri::command]
pub async fn remove_content(id: String, state: State<'_, HubState>) -> Result<(), String> {
    // End the emission explicitly (tombstone + goodbye) if it was published
    let rec = state.active_announcements.write().await.remove(&id);
    if let Some(rec) = rec {
        end_announcement(state.inner(), rec).await;
    }
    stop_content_server_if_idle(state.inner()).await;
    let removed = state.local_content.write().await.remove(&id);
    if let Some(item) = removed {
        cleanup_item_storage(&item);
    }
    Ok(())
}

/// Stop announcing a single content item via mDNS without removing the content itself.
#[tauri::command]
pub async fn unpublish_content(id: String, state: State<'_, HubState>) -> Result<(), String> {
    let rec = state.active_announcements.write().await.remove(&id);
    if let Some(rec) = rec {
        end_announcement(state.inner(), rec).await;
    }
    stop_content_server_if_idle(state.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn unpublish_all(state: State<'_, HubState>) -> Result<(), String> {
    let announcements = state
        .active_announcements
        .write()
        .await
        .drain()
        .collect::<Vec<_>>();
    for (_, rec) in announcements {
        end_announcement(state.inner(), rec).await;
    }
    stop_content_server_if_idle(state.inner()).await;
    Ok(())
}

// ── Publishing ────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct PublishArgs {
    pub content_id: String,
    pub target_device: Option<String>,
}

/// Start ephemeral HTTP server (if needed) + announce via mDNS.
#[tauri::command]
pub async fn publish_content(
    args: PublishArgs,
    state: State<'_, HubState>,
    app: AppHandle,
) -> Result<(), String> {
    let identity = state
        .identity
        .read()
        .await
        .clone()
        .ok_or("Identity not configured")?;
    let content_store: ContentStore = state.local_content.clone();

    // Start content server if not already running (prefers port 7473)
    let port = {
        let existing = state.server_port.read().await;
        if let Some(p) = *existing {
            p
        } else {
            drop(existing);
            let (port, shutdown_tx) = start_content_server(identity.clone(), content_store)
                .await
                .map_err(|e| e.to_string())?;
            *state.server_shutdown.write().await = Some(shutdown_tx);
            *state.server_port.write().await = Some(port);
            // On desktop: check firewall and notify the frontend if the rule is missing.
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            spawn_firewall_check(app.clone(), port);
            port
        }
    };

    start_server_guard(&state, app.clone()).await;

    let content = state.local_content.read().await;
    let item = content.get(&args.content_id).ok_or("Content not found")?;

    let send_mode = match args.target_device {
        None => fenix_hub_core::protocol::SendMode::Broadcast {},
        Some(ref target) => fenix_hub_core::protocol::SendMode::Direct {
            target_device: target.clone(),
        },
    };

    let announcement = compact_announcement_for_mdns(Announcement {
        protocol_version: fenix_hub_core::protocol::PROTOCOL_VERSION,
        group_id: identity.group_id(),
        content_id: item.id.clone(),
        device_name: identity.device_name.clone(),
        preview: preview_for_announcement(item),
        content_type: item.content_type.clone(),
        size_bytes: item.size_bytes,
        file_name: item.file_name.clone(),
        mime_type: item.mime_type.clone(),
        send_mode,
        created_at: item.created_at,
        port,
        gone: false,
    });

    // Get local IP for mDNS announcement
    let local_ip = local_ipv4().ok_or("Cannot determine local IP")?;

    let instance_name =
        announce_content(&state.mdns, &announcement, local_ip).map_err(|e| e.to_string())?;

    state.active_announcements.write().await.insert(
        args.content_id.clone(),
        crate::state::AnnouncementRecord {
            instance_name,
            announcement,
            local_ip: std::net::IpAddr::V4(local_ip),
        },
    );
    tracing::info!("Published {} on port {} via mDNS", args.content_id, port);
    Ok(())
}

/// Publish multiple content items in one call — server guard is started only once
/// for the whole batch instead of once per item.
#[tauri::command]
pub async fn publish_all(
    content_ids: Vec<String>,
    state: State<'_, HubState>,
    app: AppHandle,
) -> Result<(), String> {
    if content_ids.is_empty() {
        return Ok(());
    }

    let identity = state
        .identity
        .read()
        .await
        .clone()
        .ok_or("Identity not configured")?;
    let content_store: ContentStore = state.local_content.clone();

    // Start content server once for the whole batch
    let port = {
        let existing = state.server_port.read().await;
        if let Some(p) = *existing {
            p
        } else {
            drop(existing);
            let (port, shutdown_tx) = start_content_server(identity.clone(), content_store)
                .await
                .map_err(|e| e.to_string())?;
            *state.server_shutdown.write().await = Some(shutdown_tx);
            *state.server_port.write().await = Some(port);
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            spawn_firewall_check(app.clone(), port);
            port
        }
    };

    // Start server guard ONCE for the entire batch
    start_server_guard(&state, app.clone()).await;

    let local_ip = local_ipv4().ok_or("Cannot determine local IP")?;
    let content = state.local_content.read().await;

    for content_id in content_ids {
        let item = match content.get(&content_id) {
            Some(item) => item,
            None => {
                tracing::warn!("publish_all: content {} not found, skipping", content_id);
                continue;
            }
        };

        let announcement = compact_announcement_for_mdns(Announcement {
            protocol_version: fenix_hub_core::protocol::PROTOCOL_VERSION,
            group_id: identity.group_id(),
            content_id: item.id.clone(),
            device_name: identity.device_name.clone(),
            preview: preview_for_announcement(item),
            content_type: item.content_type.clone(),
            size_bytes: item.size_bytes,
            file_name: item.file_name.clone(),
            mime_type: item.mime_type.clone(),
            send_mode: fenix_hub_core::protocol::SendMode::Broadcast {},
            created_at: item.created_at,
            port,
            gone: false,
        });

        let instance_name = match announce_content(&state.mdns, &announcement, local_ip) {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!("publish_all: failed to announce {}: {}", content_id, e);
                continue;
            }
        };

        state.active_announcements.write().await.insert(
            content_id.clone(),
            crate::state::AnnouncementRecord {
                instance_name,
                announcement,
                local_ip: std::net::IpAddr::V4(local_ip),
            },
        );
        tracing::info!("Published {} on port {} via mDNS", content_id, port);
    }
    Ok(())
}

/// Stop the content server and remove all mDNS announcements (user closed hub).
#[tauri::command]
pub async fn stop_server(state: State<'_, HubState>) -> Result<(), String> {
    stop_active_shares(state.inner()).await;
    tracing::info!("Hub server stopped, all announcements removed");
    Ok(())
}

/// Copy a local item directly to the system clipboard (click-to-copy).
#[tauri::command]
pub async fn write_local_to_clipboard(
    id: String,
    state: State<'_, HubState>,
) -> Result<(), String> {
    let content = state.local_content.read().await;
    let item = content.get(&id).ok_or("Content not found")?;
    write_item_to_clipboard(item).map_err(|e| e.to_string())?;
    tracing::info!("Copied local item {} to clipboard", id);
    Ok(())
}

#[derive(Serialize)]
pub struct DragPayloadDto {
    pub text: Option<String>,
    pub uri_list: Option<String>,
}

/// Builds what the frontend needs to start a drag with real content.
///
/// Pure payload building: no clipboard side effects. It used to write every
/// hovered card to the system clipboard, so just moving the mouse over the hub
/// replaced whatever the user had copied.
#[tauri::command]
pub async fn prepare_local_drag(
    id: String,
    state: State<'_, HubState>,
) -> Result<DragPayloadDto, String> {
    let content = state.local_content.read().await;
    let item = content.get(&id).ok_or("Content not found")?;

    let payload = match &item.data {
        ContentData::Text(text) => DragPayloadDto {
            text: Some(text.clone()),
            uri_list: None,
        },
        ContentData::FilePath(path) => {
            let value = format!("file://{}", path.to_string_lossy());
            DragPayloadDto {
                text: Some(path.to_string_lossy().to_string()),
                uri_list: Some(value),
            }
        }
        ContentData::Bytes(bytes) => {
            let path = temp_store::write_item_bytes(
                &item.id,
                item.file_name.as_deref().unwrap_or("fenixhub-item.bin"),
                bytes,
            )
            .map_err(|e| e.to_string())?;
            let value = format!("file://{}", path.to_string_lossy());
            DragPayloadDto {
                text: Some(path.to_string_lossy().to_string()),
                uri_list: Some(value),
            }
        }
        ContentData::Empty => DragPayloadDto {
            text: None,
            uri_list: None,
        },
    };

    Ok(payload)
}

#[tauri::command]
pub async fn start_native_file_drag(
    id: String,
    state: State<'_, HubState>,
    #[allow(unused_variables)] app: tauri::AppHandle,
) -> Result<(), String> {
    let content = state.local_content.read().await;
    let item = content.get(&id).ok_or("Content not found")?;
    #[allow(unused_variables)]
    let path = match &item.data {
        ContentData::FilePath(p) => p.to_string_lossy().to_string(),
        ContentData::Bytes(bytes) => crate::temp_store::write_item_bytes(
            &item.id,
            item.file_name.as_deref().unwrap_or("fenixhub-item.bin"),
            bytes,
        )
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .to_string(),
        _ => return Err("Item has no file data".to_string()),
    };
    drop(content);
    #[cfg(target_os = "windows")]
    app.run_on_main_thread(move || {
        crate::drop_target::start_native_file_drag(path);
    })
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ── Peer content ──────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_peers(state: State<'_, HubState>) -> Result<Vec<Announcement>, String> {
    let peers = state.peer_content.read().await;
    Ok(peers.values().map(|(a, _)| a.clone()).collect())
}

/// Pull content from a peer via HTTP and store it in the local hub history.
#[tauri::command]
pub async fn pull_peer_content(
    content_id: String,
    state: State<'_, HubState>,
    app: AppHandle,
) -> Result<ContentItemDto, String> {
    let (announcement, peer_ip, pulled) = match ensure_peer_cached(&content_id, &state).await {
        Ok(v) => v,
        Err(e) => {
            remove_stale_peer(&content_id, &state, &app).await;
            return Err(e);
        }
    };
    let item = build_peer_item(&announcement, pulled)?;

    // Persist pulled item to disk history
    match &item.data {
        ContentData::Text(ref t) => {
            temp_store::write_text_content(&item.id, t).ok();
            temp_store::write_item_meta(&item, "text").ok();
        }
        _ => {
            temp_store::write_item_meta(&item, "bytes").ok();
        }
    }

    let dto = ContentItemDto::from(&item);
    state
        .local_content
        .write()
        .await
        .insert(item.id.clone(), item);
    evict_fifo(&state).await;

    tracing::info!(
        "Pulled {} from {} ({})",
        content_id,
        announcement.device_name,
        peer_ip
    );

    Ok(dto)
}

#[derive(Serialize)]
pub struct CopyPeerResult {
    /// Absolute path to the cached file, if the content is an image.
    /// The frontend uses this to show a thumbnail preview without re-downloading.
    pub cached_path: Option<String>,
}

/// Remove a peer from the store and notify the frontend that it's gone.
/// Called when an HTTP pull fails because the peer is no longer reachable.
async fn remove_stale_peer(content_id: &str, state: &State<'_, HubState>, app: &AppHandle) {
    let removed = state.peer_content.write().await.remove(content_id);
    let device_name = removed.map(|(ann, _)| ann.device_name).unwrap_or_default();
    tracing::info!("Removing stale peer content: {content_id} (device: {device_name})");
    if let Some(win) = app.get_webview_window("hub") {
        let _ = win.emit(
            "peer-content-gone",
            crate::discovery::PeerGonePayload {
                content_id: content_id.to_string(),
                device_name,
            },
        );
    }
}

#[tauri::command]
pub async fn copy_peer_content(
    content_id: String,
    state: State<'_, HubState>,
    app: AppHandle,
) -> Result<CopyPeerResult, String> {
    let (announcement, peer_ip) = {
        let peers = state.peer_content.read().await;
        let (ann, ip) = peers.get(&content_id).ok_or("Peer content not found")?;
        (ann.clone(), *ip)
    };
    let received_path = peer_received_path(&content_id, &announcement);
    let content_type = announcement.content_type.clone();

    // Fast path: if peer payload is already cached on disk, copy that file path
    // directly to the clipboard (CF_HDROP on Windows) without rebuilding previews.
    // The cache is only trusted when it holds the full announced payload.
    if content_type != fenix_hub_core::content::ContentType::Text
        && received_path.exists()
        && !cached_copy_is_complete(&received_path, announcement.size_bytes)
    {
        tracing::warn!(
            "Discarding incomplete cached copy of {content_id} before copying it"
        );
        let _ = std::fs::remove_file(&received_path);
    }
    if content_type != fenix_hub_core::content::ContentType::Text && received_path.exists() {
        let path = received_path.clone();
        let clip_type = content_type.clone();
        tokio::task::spawn_blocking(move || clipboard_set_file(&path, &clip_type))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;

        let cached_path = if content_type == fenix_hub_core::content::ContentType::Image {
            received_path.to_str().map(ToOwned::to_owned)
        } else {
            None
        };

        tracing::info!(
            "Copied {} from {} ({}) to clipboard",
            content_id,
            announcement.device_name,
            peer_ip
        );
        return Ok(CopyPeerResult { cached_path });
    }

    let pull_result = ensure_peer_cached(&content_id, &state).await;
    let (announcement, peer_ip, pulled) = match pull_result {
        Ok(v) => v,
        Err(e) => {
            // Peer unreachable — remove stale entry and notify frontend.
            remove_stale_peer(&content_id, &state, &app).await;
            return Err(e);
        }
    };
    let content_type = announcement.content_type.clone();

    let cached_path = if content_type == fenix_hub_core::content::ContentType::Image {
        let p = peer_received_path(&content_id, &announcement);
        if p.exists() {
            p.to_str().map(ToOwned::to_owned)
        } else {
            None
        }
    } else {
        None
    };

    match content_type {
        fenix_hub_core::content::ContentType::Text => {
            let text = String::from_utf8(pulled.bytes).map_err(|e| e.to_string())?;
            tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                set_clipboard_text(text)?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        }
        fenix_hub_core::content::ContentType::Image
        | fenix_hub_core::content::ContentType::File
        | fenix_hub_core::content::ContentType::Folder => {
            let path = pulled.file_path.clone().or_else(|| {
                let p = peer_received_path(&content_id, &announcement);
                if p.exists() {
                    Some(p)
                } else {
                    None
                }
            });

            if let Some(path) = path {
                let clip_type = announcement.content_type.clone();
                tokio::task::spawn_blocking(move || clipboard_set_file(&path, &clip_type))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
            } else {
                let item = build_peer_item(&announcement, pulled)?;
                tokio::task::spawn_blocking(move || write_item_to_clipboard(&item))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
            }
        }
    }

    tracing::info!(
        "Copied {} from {} ({}) to clipboard",
        content_id,
        announcement.device_name,
        peer_ip
    );
    Ok(CopyPeerResult { cached_path })
}

#[derive(Serialize)]
pub struct SaveContentResult {
    pub saved: bool,
    pub path: Option<String>,
}

#[tauri::command]
pub async fn save_peer_content_as(
    content_id: String,
    state: State<'_, HubState>,
    app: AppHandle,
) -> Result<SaveContentResult, String> {
    // Read announcement metadata without downloading yet.
    let (announcement, peer_ip) = {
        let peers = state.peer_content.read().await;
        let (ann, ip) = peers.get(&content_id).ok_or("Peer content not found")?;
        (ann.clone(), *ip)
    };

    // Suggest a file name from announcement metadata (no download needed).
    let suggested_name = announcement.file_name.clone().unwrap_or_else(|| {
        default_file_name(
            announcement.content_type.clone(),
            announcement.mime_type.as_deref(),
            &announcement.content_id,
        )
    });

    // Show save dialog first — if cancelled, skip the download entirely.
    let Some(target_path) = rfd::FileDialog::new()
        .set_file_name(&suggested_name)
        .save_file()
    else {
        return Ok(SaveContentResult {
            saved: false,
            path: None,
        });
    };

    // Serve from cache when available; otherwise pull directly to the target
    // without writing to the cache (avoid duplicating large files on disk).
    let temp_path = peer_received_path(&content_id, &announcement);
    if temp_path.exists() {
        if let Err(e) = std::fs::copy(&temp_path, &target_path) {
            remove_stale_peer(&content_id, &state, &app).await;
            return Err(e.to_string());
        }
    } else {
        let identity = state
            .identity
            .read()
            .await
            .clone()
            .ok_or("Identity not configured")?;

        let pull_result = if announcement.content_type == fenix_hub_core::content::ContentType::Text
        {
            fenix_hub_core::client::pull_content(peer_ip, announcement.port, &content_id, &identity)
                .await
                .map(|pulled| {
                    let _ = std::fs::write(&target_path, &pulled.bytes);
                    pulled
                })
        } else {
            fenix_hub_core::client::pull_content_to_file(
                peer_ip,
                announcement.port,
                &content_id,
                &identity,
                &target_path,
            )
            .await
            .map(|_ctype| fenix_hub_core::client::PulledContent {
                bytes: vec![],
                file_path: Some(target_path.clone()),
                file_name: announcement.file_name.clone(),
                mime_type: announcement.mime_type.clone(),
            })
        };

        if let Err(e) = pull_result {
            // Peer unreachable — remove stale entry and notify frontend.
            remove_stale_peer(&content_id, &state, &app).await;
            return Err(e.to_string());
        }
    }

    tracing::info!(
        "Saved {} from {} ({}) to {}",
        content_id,
        announcement.device_name,
        peer_ip,
        target_path.display()
    );

    Ok(SaveContentResult {
        saved: true,
        path: Some(target_path.to_string_lossy().to_string()),
    })
}
#[tauri::command]
pub async fn save_local_content_as(
    id: String,
    state: State<'_, HubState>,
) -> Result<SaveContentResult, String> {
    let content = state.local_content.read().await;
    let item = content.get(&id).ok_or("Content not found")?;
    let suggested_name = item.file_name.clone().unwrap_or_else(|| {
        default_file_name(
            item.content_type.clone(),
            item.mime_type.as_deref(),
            &item.id,
        )
    });

    let Some(target_path) = rfd::FileDialog::new()
        .set_file_name(&suggested_name)
        .save_file()
    else {
        return Ok(SaveContentResult {
            saved: false,
            path: None,
        });
    };

    save_item_to_path(item, &target_path).map_err(|e| e.to_string())?;
    tracing::info!("Saved local item {} to {}", id, target_path.display());

    Ok(SaveContentResult {
        saved: true,
        path: Some(target_path.to_string_lossy().to_string()),
    })
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Returns the temp path where a received peer file is cached.
/// `~/.cache/fenix-hub/received/<content_id>[.<ext>]`
fn peer_received_path(content_id: &str, announcement: &Announcement) -> std::path::PathBuf {
    let dir = received_cache_dir();
    let _ = std::fs::create_dir_all(&dir);

    // Derive extension from the file name or MIME type.
    // Text content always gets .txt regardless of MIME to avoid mime_guess
    // returning unusual extensions like .asm for text/plain.
    let ext: Option<String> =
        if announcement.content_type == fenix_hub_core::content::ContentType::Text {
            Some("txt".to_string())
        } else {
            announcement
                .file_name
                .as_deref()
                .and_then(|n| std::path::Path::new(n).extension())
                .and_then(|e| e.to_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    announcement
                        .mime_type
                        .as_deref()
                        .and_then(|m| mime_guess::get_mime_extensions_str(m))
                        .and_then(|exts| exts.first())
                        .map(|s| s.to_string())
                })
        };

    match ext {
        Some(e) => dir.join(format!("{content_id}.{e}")),
        None => dir.join(content_id),
    }
}

fn received_cache_dir() -> std::path::PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
        .join("fenix-hub")
        .join("received")
}

fn prune_received_cache_fifo(max_files: usize) {
    let dir = received_cache_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };

    let mut files: Vec<(SystemTime, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            if !file_type.is_file() {
                return None;
            }

            let path = entry.path();
            let metadata = entry.metadata().ok()?;
            let timestamp = metadata
                .modified()
                .or_else(|_| metadata.created())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((timestamp, path))
        })
        .collect();

    if files.len() <= max_files {
        return;
    }

    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let remove_count = files.len().saturating_sub(max_files);
    for (_, path) in files.into_iter().take(remove_count) {
        if let Err(error) = std::fs::remove_file(&path) {
            tracing::warn!(
                "Failed to remove old received cache file {:?}: {}",
                path,
                error
            );
        }
    }
}

/// Pull peer content, using the disk cache when available.
/// On cache miss the content is fetched, decrypted, and written to disk
/// before being returned — subsequent calls skip the network entirely.
async fn ensure_peer_cached(
    content_id: &str,
    state: &State<'_, HubState>,
) -> Result<
    (
        Announcement,
        std::net::IpAddr,
        fenix_hub_core::client::PulledContent,
    ),
    String,
> {
    let peers = state.peer_content.read().await;
    let (announcement, peer_ip) = peers.get(content_id).ok_or("Peer content not found")?;
    let announcement = announcement.clone();
    let peer_ip = *peer_ip;
    drop(peers);

    let temp_path = peer_received_path(content_id, &announcement);

    // A cache file is only trusted when it is exactly the announced size.
    // An interrupted copy used to leave a truncated file behind, and the next
    // "copy" happily put those cut bytes on the clipboard.
    if temp_path.exists() && !cached_copy_is_complete(&temp_path, announcement.size_bytes) {
        tracing::warn!(
            "Dropping incomplete cache for {content_id}: {:?} has {} B, expected {} B",
            temp_path,
            std::fs::metadata(&temp_path).map(|m| m.len()).unwrap_or(0),
            announcement.size_bytes
        );
        let _ = std::fs::remove_file(&temp_path);
    }

    if temp_path.exists() {
        tracing::debug!("Cache hit for {content_id}: {:?}", temp_path);
        // For File/Folder type: avoid loading large files into RAM — point at the cached path.
        let pulled = if matches!(
            announcement.content_type,
            fenix_hub_core::content::ContentType::File
                | fenix_hub_core::content::ContentType::Folder
        ) {
            fenix_hub_core::client::PulledContent {
                bytes: vec![],
                file_path: Some(temp_path.clone()),
                file_name: announcement.file_name.clone(),
                mime_type: announcement.mime_type.clone(),
            }
        } else {
            let bytes = std::fs::read(&temp_path).map_err(|e| e.to_string())?;
            fenix_hub_core::client::PulledContent {
                bytes,
                file_path: None,
                file_name: announcement.file_name.clone(),
                mime_type: announcement.mime_type.clone(),
            }
        };
        return Ok((announcement, peer_ip, pulled));
    }

    tracing::debug!("Cache miss for {content_id}, pulling from {peer_ip}");
    let identity = state
        .identity
        .read()
        .await
        .clone()
        .ok_or("Identity not configured")?;

    // Pull into a temporary file and only promote it when the whole payload
    // arrived. Transient Wi-Fi drops are retried once; a second failure is
    // reported as an explicit error instead of a truncated clipboard entry.
    let mut last_error = String::new();
    for attempt in 1..=PEER_PULL_ATTEMPTS {
        match pull_peer_payload_to_cache(content_id, &announcement, peer_ip, &identity, &temp_path)
            .await
        {
            Ok(pulled) => {
                prune_received_cache_fifo(RECEIVED_CACHE_MAX_FILES);
                return Ok((announcement, peer_ip, pulled));
            }
            Err(error) => {
                tracing::warn!(
                    "Pull attempt {attempt}/{PEER_PULL_ATTEMPTS} for {content_id} failed: {error}"
                );
                last_error = error;
                let _ = std::fs::remove_file(peer_cache_part_path(&temp_path));
                if attempt < PEER_PULL_ATTEMPTS {
                    tokio::time::sleep(PEER_PULL_RETRY_DELAY).await;
                }
            }
        }
    }

    Err(format!(
        "{PEER_INCOMPLETE_TRANSFER_PREFIX} {content_id}: {last_error}"
    ))
}

/// Downloads one peer payload into `temp_path`, atomically.
///
/// The bytes go to `<file>.part` first and are renamed only after the size
/// matches the announcement, so a card can never be marked as cached with half
/// a file.
async fn pull_peer_payload_to_cache(
    content_id: &str,
    announcement: &Announcement,
    peer_ip: std::net::IpAddr,
    identity: &GroupIdentity,
    temp_path: &std::path::Path,
) -> Result<fenix_hub_core::client::PulledContent, String> {
    let part_path = peer_cache_part_path(temp_path);
    let is_streamed = matches!(
        announcement.content_type,
        fenix_hub_core::content::ContentType::File | fenix_hub_core::content::ContentType::Folder
    );
    let _ = std::fs::remove_file(&part_path);

    let mut pulled = if is_streamed {
        // Stream directly to disk — large files never go through RAM.
        fenix_hub_core::client::pull_content_to_file(
            peer_ip,
            announcement.port,
            content_id,
            identity,
            &part_path,
        )
        .await
        .map_err(|e| e.to_string())?;
        fenix_hub_core::client::PulledContent {
            bytes: vec![],
            file_path: Some(part_path.clone()),
            file_name: announcement.file_name.clone(),
            mime_type: announcement.mime_type.clone(),
        }
    } else {
        // Text and Image: load in memory (needed for clipboard / preview generation).
        let pulled =
            fenix_hub_core::client::pull_content(peer_ip, announcement.port, content_id, identity)
                .await
                .map_err(|e| e.to_string())?;
        std::fs::write(&part_path, &pulled.bytes).map_err(|e| e.to_string())?;
        pulled
    };

    if !cached_copy_is_complete(&part_path, announcement.size_bytes) {
        let got = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&part_path);
        return Err(format!(
            "incomplete payload: {got} of {} bytes received",
            announcement.size_bytes
        ));
    }

    std::fs::rename(&part_path, temp_path).map_err(|e| e.to_string())?;
    if is_streamed {
        pulled.file_path = Some(temp_path.to_path_buf());
    }
    tracing::debug!("Cached {content_id} → {:?}", temp_path);
    Ok(pulled)
}

/// True when `path` holds exactly the payload the sender announced.
fn cached_copy_is_complete(path: &std::path::Path, expected_size: u64) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.len() == expected_size,
        Err(_) => false,
    }
}

fn peer_cache_part_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut parts = path.as_os_str().to_owned();
    parts.push(".part");
    std::path::PathBuf::from(parts)
}

fn build_peer_item(
    announcement: &Announcement,
    pulled: fenix_hub_core::client::PulledContent,
) -> Result<ContentItem, String> {
    match announcement.content_type {
        fenix_hub_core::content::ContentType::Text => {
            let text = String::from_utf8(pulled.bytes).map_err(|e| e.to_string())?;
            Ok(ContentItem::from_text(text))
        }
        fenix_hub_core::content::ContentType::Image => {
            // Use the announcement preview (already a base64 thumbnail) to avoid
            // a full JPEG decode just to build the local preview.  Only fall back
            // to generating one from bytes if the announcement has no preview.
            let preview = announcement_preview_data_url(&announcement.preview)
                .or_else(|| image_preview_data_url(&pulled.bytes, 96, 72));
            create_temp_binary_item(
                pulled.bytes,
                fenix_hub_core::content::ContentType::Image,
                pulled.file_name.or_else(|| announcement.file_name.clone()),
                pulled.mime_type.or_else(|| announcement.mime_type.clone()),
                preview.or_else(|| Some(announcement.preview.clone())),
            )
            .map_err(|e| e.to_string())
        }
        fenix_hub_core::content::ContentType::File
        | fenix_hub_core::content::ContentType::Folder => {
            let ct = announcement.content_type.clone();
            if let Some(path) = pulled.file_path {
                let final_name = pulled
                    .file_name
                    .or_else(|| announcement.file_name.clone())
                    .unwrap_or_else(|| "archivo".to_string());
                // The received cache is pruned on its own: the history keeps its copy.
                let id = uuid::Uuid::new_v4().to_string();
                let path = temp_store::import_item_file(&id, &final_name, &path)
                    .map_err(|e| e.to_string())?;
                let mut item = ContentItem::from_temp_file(
                    path,
                    ct,
                    Some(final_name),
                    pulled.mime_type.or_else(|| announcement.mime_type.clone()),
                    Some(announcement.preview.clone()),
                )
                .map_err(|e| e.to_string())?;
                item.id = id;
                Ok(item)
            } else {
                create_temp_binary_item(
                    pulled.bytes,
                    ct,
                    pulled.file_name.or_else(|| announcement.file_name.clone()),
                    pulled.mime_type.or_else(|| announcement.mime_type.clone()),
                    Some(announcement.preview.clone()),
                )
                .map_err(|e| e.to_string())
            }
        }
    }
}

fn preview_for_announcement(item: &ContentItem) -> String {
    if item.content_type != fenix_hub_core::content::ContentType::Image {
        return item.preview.clone();
    }

    image_bytes_from_item(item)
        .and_then(|bytes| image_preview_data_url(&bytes, 36, 28))
        .unwrap_or_else(|| item.preview.clone())
}

fn announcement_preview_data_url(preview: &str) -> Option<String> {
    preview
        .starts_with("data:image")
        .then(|| preview.to_string())
}

fn image_bytes_from_item(item: &ContentItem) -> Option<Vec<u8>> {
    match &item.data {
        ContentData::FilePath(path) => std::fs::read(path).ok(),
        ContentData::Bytes(bytes) => Some(bytes.clone()),
        _ => None,
    }
}

fn image_preview_data_url(bytes: &[u8], max_edge: u32, quality: u8) -> Option<String> {
    let image = image::load_from_memory(bytes).ok()?;
    let thumb = image.thumbnail(max_edge, max_edge).to_rgb8();
    let mut encoded = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, quality);
    encoder.encode_image(&thumb).ok()?;
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(encoded)
    ))
}

fn local_ipv4() -> Option<std::net::Ipv4Addr> {
    crate::network::local_ipv4()
}

fn save_item_to_path(item: &ContentItem, path: &std::path::Path) -> anyhow::Result<()> {
    match &item.data {
        ContentData::Text(text) => {
            std::fs::write(path, text.as_bytes())?;
        }
        ContentData::FilePath(source) => {
            std::fs::copy(source, path)?;
        }
        ContentData::Bytes(bytes) => {
            std::fs::write(path, bytes)?;
        }
        ContentData::Empty => {
            std::fs::write(path, [])?;
        }
    }
    Ok(())
}

/// Put text on the system clipboard.
///
/// On Linux the clipboard belongs to the program that set it. Creating an
/// `arboard::Clipboard`, setting text and dropping it hands the text over only
/// if a clipboard manager grabs it in time; when it doesn't, the copy is lost
/// and the user has to click "copiar" again (reported 2026-11-02: "many times
/// I need to click twice"). One handle therefore lives for the whole app.
pub(crate) fn set_clipboard_text(text: String) -> anyhow::Result<()> {
    use std::sync::{Mutex, OnceLock};
    static CLIPBOARD: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();
    let slot = CLIPBOARD.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| anyhow::anyhow!("clipboard lock poisoned"))?;
    if guard.is_none() {
        *guard = Some(arboard::Clipboard::new()?);
    }
    let first_try = guard
        .as_mut()
        .expect("clipboard set just above")
        .set_text(text.clone());
    if first_try.is_err() {
        // The handle can go stale (display server restarted): build it again once.
        *guard = Some(arboard::Clipboard::new()?);
        guard
            .as_mut()
            .expect("clipboard set just above")
            .set_text(text)?;
    }
    Ok(())
}

fn write_item_to_clipboard(item: &ContentItem) -> anyhow::Result<()> {
    match &item.data {
        ContentData::Text(text) => {
            set_clipboard_text(text.clone())?;
        }
        ContentData::FilePath(path) => {
            clipboard_set_file(path, &item.content_type)?;
        }
        ContentData::Bytes(bytes) => {
            let fname = item.file_name.as_deref().unwrap_or("fenixhub-item.bin");
            let path = temp_store::write_item_bytes(&item.id, fname, bytes)?;
            clipboard_set_file(&path, &item.content_type)?;
        }
        ContentData::Empty => {}
    }
    Ok(())
}

/// Copy a file to the clipboard.
/// Windows: CF_HDROP (like Ctrl+C in Explorer) — instant, no decode.
/// Linux:   xclip for images, arboard fallback.
fn clipboard_set_file(
    path: &std::path::Path,
    content_type: &fenix_hub_core::content::ContentType,
) -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    {
        let _ = content_type;
        return clipboard_hdrop(path);
    }

    #[cfg(not(target_os = "windows"))]
    {
        use fenix_hub_core::content::ContentType;
        if *content_type == ContentType::Image {
            let mut clipboard = arboard::Clipboard::new()?;
            clipboard_set_image_file(&mut clipboard, path)
        } else {
            clipboard_set_file_uri(path)
        }
    }
}

/// Windows CF_HDROP: writes the file path to clipboard as a shell file-copy.
/// Instant — no image decoding. Accepted by Telegram, Discord, WhatsApp, etc.
#[cfg(target_os = "windows")]
fn clipboard_hdrop(path: &std::path::Path) -> anyhow::Result<()> {
    // DROPFILES header (20 bytes):
    //   pFiles (u32) = 20  — byte offset to the file list
    //   pt.x/y (i32) = 0  — unused drop point
    //   fNC (u32) = 0      — client area
    //   fWide (u32) = 1    — Unicode path list
    // File list: UTF-16LE path + null + null (double-null = end of list)
    let path_str = path.to_string_lossy();
    let mut utf16: Vec<u16> = path_str.encode_utf16().collect();
    utf16.push(0); // path null terminator
    utf16.push(0); // list null terminator

    let mut buf = vec![0u8; 20 + utf16.len() * 2];
    buf[0..4].copy_from_slice(&20u32.to_le_bytes()); // pFiles
    buf[16..20].copy_from_slice(&1u32.to_le_bytes()); // fWide = TRUE
    for (i, &w) in utf16.iter().enumerate() {
        let off = 20 + i * 2;
        buf[off..off + 2].copy_from_slice(&w.to_le_bytes());
    }

    use clipboard_win::{raw, Clipboard};
    let _clip = Clipboard::new_attempts(10).map_err(|e| anyhow::anyhow!("{e}"))?;
    raw::empty().map_err(|e| anyhow::anyhow!("{e}"))?;
    // CF_HDROP = 15
    clipboard_win::raw::set_without_clear(15, &buf).map_err(|e| anyhow::anyhow!("{e}"))?;
    tracing::debug!("Set clipboard via CF_HDROP: {}", path.display());
    Ok(())
}

/// Linux/macOS file clipboard: writes a text/uri-list entry so file managers
/// (Nautilus, Dolphin, Thunar…) treat it as a file and not as plain text.
/// Tries wl-copy (Wayland) first, then xclip (X11), then arboard text fallback.
#[cfg(not(target_os = "windows"))]
fn clipboard_set_file_uri(path: &std::path::Path) -> anyhow::Result<()> {
    let uri = format!("file://{}\n", path.to_string_lossy());

    // Wayland
    #[cfg(target_os = "linux")]
    if std::env::var("WAYLAND_DISPLAY").is_ok() {
        let mut child = std::process::Command::new("wl-copy")
            .args(["--type", "text/uri-list"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(ref mut child) = child {
            if let Some(stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = {
                    let mut s = stdin;
                    s.write_all(uri.as_bytes())
                };
            }
            if child.wait().map(|s| s.success()).unwrap_or(false) {
                return Ok(());
            }
        }
        tracing::warn!("wl-copy not found or failed, falling back to arboard");
    }

    // X11
    #[cfg(target_os = "linux")]
    {
        let mut child = std::process::Command::new("xclip")
            .args(["-selection", "clipboard", "-t", "text/uri-list", "-i"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(ref mut child) = child {
            if let Some(stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = {
                    let mut s = stdin;
                    s.write_all(uri.as_bytes())
                };
            }
            if child.wait().map(|s| s.success()).unwrap_or(false) {
                return Ok(());
            }
        }
        tracing::warn!("xclip not found or failed, falling back to arboard text");
    }

    // Fallback: plain text path (works for terminal pastes at least)
    set_clipboard_text(path.to_string_lossy().to_string())?;
    Ok(())
}

/// Linux/macOS image clipboard: xclip for X11, arboard fallback.
/// Not called on Windows — use clipboard_hdrop instead.
#[cfg(not(target_os = "windows"))]
fn clipboard_set_image_file(
    clipboard: &mut arboard::Clipboard,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    // ── Linux Wayland: wl-copy ───────────────────────────────────────────────
    #[cfg(target_os = "linux")]
    if std::env::var("WAYLAND_DISPLAY").is_ok() {
        if let Ok(file) = std::fs::File::open(path) {
            let mut child = std::process::Command::new("wl-copy")
                .args(["--type", "image/png"])
                .stdin(file)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            if let Ok(ref mut c) = child {
                if c.wait().map(|s| s.success()).unwrap_or(false) {
                    return Ok(());
                }
            }
            tracing::warn!("wl-copy failed for image, falling back to arboard RGBA decode");
        }
    }

    // ── Linux X11: xclip ────────────────────────────────────────────────────
    #[cfg(target_os = "linux")]
    if std::env::var("WAYLAND_DISPLAY").is_err() {
        if let Ok(file) = std::fs::File::open(path) {
            let mut child = std::process::Command::new("xclip")
                .args(["-selection", "clipboard", "-t", "image/png", "-i"])
                .stdin(file)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            if let Ok(ref mut c) = child {
                if c.wait().map(|s| s.success()).unwrap_or(false) {
                    return Ok(());
                }
            }
            tracing::warn!("xclip failed for image, falling back to arboard RGBA decode");
        }
    }

    // ── Fallback: full RGBA8 decode via arboard ───────────────────────────────
    let img = image::open(path)?.to_rgba8();
    let width = img.width() as usize;
    let height = img.height() as usize;
    clipboard.set_image(arboard::ImageData {
        width,
        height,
        bytes: img.into_raw().into(),
    })?;
    Ok(())
}

fn create_temp_binary_item(
    bytes: Vec<u8>,
    content_type: fenix_hub_core::content::ContentType,
    file_name: Option<String>,
    mime_type: Option<String>,
    preview: Option<String>,
) -> anyhow::Result<ContentItem> {
    let temp_id = uuid::Uuid::new_v4().to_string();
    let default_name =
        default_file_name(content_type.clone(), mime_type.as_deref(), temp_id.as_str());
    let final_name = file_name.unwrap_or(default_name);
    let path = temp_store::write_item_bytes(&temp_id, &final_name, &bytes)?;
    let mut item =
        ContentItem::from_temp_file(path, content_type, Some(final_name), mime_type, preview)?;
    // Same id as the folder with the bytes: meta.json goes there too, which is
    // what lets the item come back after a restart and be deleted whole.
    item.id = temp_id;
    Ok(item)
}

fn default_file_name(
    content_type: fenix_hub_core::content::ContentType,
    mime_type: Option<&str>,
    seed: &str,
) -> String {
    let extension = mime_type
        .and_then(extension_from_mime)
        .unwrap_or_else(|| match content_type {
            fenix_hub_core::content::ContentType::Image => "png",
            fenix_hub_core::content::ContentType::File => "bin",
            fenix_hub_core::content::ContentType::Text => "txt",
            fenix_hub_core::content::ContentType::Folder => "zip",
        });
    format!("fenixhub-{}.{}", seed, extension)
}

fn extension_from_mime(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "application/pdf" => Some("pdf"),
        "text/plain" | "text/plain; charset=utf-8" => Some("txt"),
        "application/zip" => Some("zip"),
        _ => None,
    }
}

fn cleanup_item_storage(item: &ContentItem) {
    temp_store::remove_item(&item.id).ok();
}

async fn evict_fifo(state: &State<'_, HubState>) {
    match temp_store::enforce_fifo(temp_store::MAX_HISTORY_ITEMS) {
        Ok(evicted) if !evicted.is_empty() => {
            let mut content = state.local_content.write().await;
            for id in &evicted {
                content.remove(id);
            }
            drop(content);
            for id in &evicted {
                let rec = state.active_announcements.write().await.remove(id);
                if let Some(rec) = rec {
                    end_announcement(state.inner(), rec).await;
                }
            }
            stop_content_server_if_idle(state.inner()).await;
            tracing::debug!("FIFO evicted {} old item(s)", evicted.len());
        }
        Err(e) => tracing::warn!("FIFO enforcement failed: {}", e),
        _ => {}
    }
}

#[tauri::command]
pub async fn paste_clipboard_content(
    state: State<'_, HubState>,
) -> Result<Vec<ContentItemDto>, String> {
    let clipboard_text = tokio::task::spawn_blocking(read_clipboard_text)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;

    if let Some(text) = clipboard_text.as_deref() {
        let mut pasted_items = Vec::new();
        for path in clipboard_paths_from_text(text) {
            if path.exists() {
                pasted_items.push(add_file_by_path_inner(path, &state).await?);
            }
        }
        if !pasted_items.is_empty() {
            return Ok(pasted_items);
        }
    }

    if let Some(item) = paste_clipboard_image(&state).await? {
        return Ok(vec![item]);
    }

    if let Some(text) = clipboard_text {
        return Ok(vec![add_text_content_inner(text, &state).await?]);
    }

    Ok(Vec::new())
}

struct ClipboardImageBytes {
    bytes: Vec<u8>,
    mime_type: &'static str,
}

async fn paste_clipboard_image(
    state: &State<'_, HubState>,
) -> Result<Option<ContentItemDto>, String> {
    let image = tokio::task::spawn_blocking(read_clipboard_image)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;

    let Some(image) = image else {
        return Ok(None);
    };

    let id = uuid::Uuid::new_v4().to_string();
    let ext = extension_from_mime(image.mime_type).unwrap_or("png");
    let file_name = format!("clipboard-{}.{}", &id[..8], ext);
    let preview = image_preview_data_url(&image.bytes, 96, 72);
    let item = create_temp_binary_item(
        image.bytes,
        fenix_hub_core::content::ContentType::Image,
        Some(file_name),
        Some(image.mime_type.to_string()),
        preview,
    )
    .map_err(|e| e.to_string())?;
    temp_store::write_item_meta(&item, "bytes").ok();
    let dto = ContentItemDto::from(&item);
    state
        .local_content
        .write()
        .await
        .insert(item.id.clone(), item);
    evict_fifo(state).await;
    Ok(Some(dto))
}

fn read_clipboard_image() -> anyhow::Result<Option<ClipboardImageBytes>> {
    #[cfg(target_os = "linux")]
    if let Some(image) = read_clipboard_image_from_linux_tools() {
        return Ok(Some(image));
    }

    let mut clipboard = match arboard::Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(_) => return Ok(None),
    };
    let image = match clipboard.get_image() {
        Ok(image) => image,
        Err(_) => return Ok(None),
    };

    let width = image.width as u32;
    let height = image.height as u32;
    let rgba = image.bytes.into_owned();
    let rgba = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| anyhow::anyhow!("Invalid clipboard image dimensions"))?;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba).write_to(&mut png, image::ImageFormat::Png)?;
    Ok(Some(ClipboardImageBytes {
        bytes: png.into_inner(),
        mime_type: "image/png",
    }))
}

#[cfg(target_os = "linux")]
fn read_clipboard_image_from_linux_tools() -> Option<ClipboardImageBytes> {
    const IMAGE_TARGETS: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif"];

    for target in IMAGE_TARGETS {
        for (command, args) in [
            ("wl-paste", vec!["--type", *target]),
            (
                "xclip",
                vec!["-selection", "clipboard", "-o", "-t", *target],
            ),
        ] {
            let Some(bytes) = command_output_bytes(command, &args) else {
                continue;
            };
            let Some(mime_type) = image_mime_from_magic(&bytes) else {
                continue;
            };
            return Some(ClipboardImageBytes { bytes, mime_type });
        }
    }

    None
}

fn read_clipboard_text() -> anyhow::Result<Option<String>> {
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        if let Ok(text) = clipboard.get_text() {
            if let Some(text) = clipboard_text_if_valid(text) {
                return Ok(Some(text));
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        for (command, args) in [
            ("wl-paste", &["-n", "--type", "text/uri-list"][..]),
            (
                "wl-paste",
                &["-n", "--type", "text/plain;charset=utf-8"][..],
            ),
            ("wl-paste", &["-n", "--type", "text/plain"][..]),
            (
                "xclip",
                &["-selection", "clipboard", "-o", "-t", "text/uri-list"][..],
            ),
            (
                "xclip",
                &[
                    "-selection",
                    "clipboard",
                    "-o",
                    "-t",
                    "text/plain;charset=utf-8",
                ][..],
            ),
            (
                "xclip",
                &["-selection", "clipboard", "-o", "-t", "text/plain"][..],
            ),
            (
                "xclip",
                &["-selection", "clipboard", "-o", "-t", "UTF8_STRING"][..],
            ),
            (
                "xclip",
                &["-selection", "clipboard", "-o", "-t", "STRING"][..],
            ),
        ] {
            if !command_exists(command) {
                continue;
            }
            if let Some(text) = command_output_text(command, args) {
                return Ok(Some(text));
            }
        }
    }

    Ok(None)
}

#[cfg(target_os = "linux")]
fn command_output_bytes(command: &str, args: &[&str]) -> Option<Vec<u8>> {
    if !command_exists(command) {
        return None;
    }
    let output = std::process::Command::new(command)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    Some(output.stdout)
}

#[cfg(target_os = "linux")]
fn command_output_text(command: &str, args: &[&str]) -> Option<String> {
    let bytes = command_output_bytes(command, args)?;
    let text = String::from_utf8(bytes).ok()?;
    clipboard_text_if_valid(text)
}

fn clipboard_text_if_valid(text: String) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || looks_like_binary_clipboard_text(text) {
        return None;
    }
    Some(text.to_string())
}

fn looks_like_binary_clipboard_text(text: &str) -> bool {
    if looks_like_lossy_image_text(text) {
        return true;
    }

    let mut total = 0usize;
    let mut control = 0usize;
    for ch in text.chars().take(512) {
        total += 1;
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t') {
            control += 1;
        }
    }

    control >= 2 || (total > 0 && control * 20 > total)
}

fn looks_like_lossy_image_text(text: &str) -> bool {
    let sample: String = text.chars().take(128).collect();
    let sample = sample.trim_start_matches('\u{feff}');
    let sample = sample.trim_start_matches('\u{fffd}');

    sample.starts_with("PNG\r\n\u{1a}\n")
        || (sample.starts_with("PNG") && sample.contains("IHDR"))
        || sample.starts_with("GIF87a")
        || sample.starts_with("GIF89a")
        || sample.starts_with("RIFF") && sample.get(8..12) == Some("WEBP")
        || sample.contains("JFIF")
        || sample.contains("Exif")
}

fn image_mime_from_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn clipboard_paths_from_text(text: &str) -> Vec<std::path::PathBuf> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            if let Some(uri) = line.strip_prefix("file://") {
                return path_from_file_uri(uri);
            }
            let path = std::path::PathBuf::from(line);
            if path.is_absolute() {
                Some(path)
            } else {
                None
            }
        })
        .collect()
}

fn path_from_file_uri(uri: &str) -> Option<std::path::PathBuf> {
    let path_part = if let Some(path) = uri.strip_prefix('/') {
        format!("/{}", path)
    } else {
        let (host, path) = uri.split_once('/')?;
        if !host.is_empty() && host != "localhost" {
            return None;
        }
        format!("/{}", path)
    };
    Some(std::path::PathBuf::from(percent_decode(&path_part)))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    out.push(value);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Add a file by filesystem path — avoids base64 round-trip for drag & drop from Explorer.
/// Rust reads the bytes directly; the WebView never sees the raw data.
#[tauri::command]
pub async fn add_file_by_path(
    path: String,
    state: State<'_, HubState>,
) -> Result<ContentItemDto, String> {
    add_file_by_path_inner(std::path::PathBuf::from(path), &state).await
}

async fn add_file_by_path_inner(
    path: std::path::PathBuf,
    state: &State<'_, HubState>,
) -> Result<ContentItemDto, String> {
    // Deduplicate: same source path already in hub → return existing
    {
        let content = state.local_content.read().await;
        for existing in content.values() {
            if existing.file_name.as_deref() == path.file_name().and_then(|n| n.to_str()) {
                if let ContentData::FilePath(ref p) = existing.data {
                    if p == &path {
                        return Ok(ContentItemDto::from(existing));
                    }
                }
            }
        }
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("fenixhub-item")
        .to_string();
    let mime_type = mime_guess::from_path(&path).first().map(|m| m.to_string());

    let is_image = mime_type
        .as_deref()
        .map_or(false, |m| m.starts_with("image/"));
    let is_text = is_text_mime(mime_type.as_deref(), &file_name);

    let content_type = if is_image {
        fenix_hub_core::content::ContentType::Image
    } else {
        fenix_hub_core::content::ContentType::File
    };

    // For text files: read as UTF-8 and use text content path (no temp binary copy needed)
    if is_text {
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let item = fenix_hub_core::content::ContentItem::from_text(text);
        // Override preview to show filename too: "script.py · def main()…"
        let mut item = item;
        item.file_name = Some(file_name.clone());
        // "script.py · first line of content…" — keep total under 80 chars
        let content_preview = item.preview.chars().take(60).collect::<String>();
        item.preview = format!("{} · {}", file_name, content_preview);
        temp_store::write_text_content(
            &item.id,
            match &item.data {
                ContentData::Text(t) => t,
                _ => "",
            },
        )
        .ok();
        temp_store::write_item_meta(&item, "text").ok();
        let dto = ContentItemDto::from(&item);
        state
            .local_content
            .write()
            .await
            .insert(item.id.clone(), item);
        evict_fifo(state).await;
        return Ok(dto);
    }

    // Folders: zip them the same way the "share folder" button does
    if path.is_dir() {
        let folder_name = file_name.clone();
        let zip_name = format!("{}.zip", folder_name);
        let zip_bytes = tokio::task::spawn_blocking({
            let fp = path.clone();
            let fn_ = folder_name.clone();
            move || zip_directory(&fp, &fn_)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;

        let file_count = count_dir_files(&path);
        let size = zip_bytes.len() as u64;
        let preview = format!(
            "{} ({} archivos, {})",
            folder_name,
            file_count,
            human_size(size)
        );
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let zip_path =
            temp_store::write_item_bytes(&id, &zip_name, &zip_bytes).map_err(|e| e.to_string())?;
        let item = ContentItem {
            id: id.clone(),
            content_type: fenix_hub_core::content::ContentType::Folder,
            preview,
            size_bytes: size,
            mime_type: Some("application/zip".to_string()),
            file_name: Some(zip_name),
            data: ContentData::FilePath(zip_path),
            created_at,
        };
        temp_store::write_item_meta(&item, "bytes").ok();
        let dto = ContentItemDto::from(&item);
        state
            .local_content
            .write()
            .await
            .insert(item.id.clone(), item);
        evict_fifo(state).await;
        return Ok(dto);
    }

    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    // The same thumbnail a pasted image gets. Without one the card shows the name.
    let (bytes, preview) = if is_image {
        tokio::task::spawn_blocking(move || {
            let preview = image_preview_data_url(&bytes, 96, 72);
            (bytes, preview)
        })
        .await
        .map_err(|e| e.to_string())?
    } else {
        (bytes, None)
    };
    let item = create_temp_binary_item(bytes, content_type, Some(file_name), mime_type, preview)
        .map_err(|e| e.to_string())?;
    temp_store::write_item_meta(&item, "bytes").ok();
    let dto = ContentItemDto::from(&item);
    state
        .local_content
        .write()
        .await
        .insert(item.id.clone(), item);
    evict_fifo(state).await;
    Ok(dto)
}

// ── Folder sharing ────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn share_folder(state: State<'_, HubState>) -> Result<Option<ContentItemDto>, String> {
    let Some(folder_path) = rfd::FileDialog::new().pick_folder() else {
        return Ok(None);
    };

    let folder_name = folder_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("folder")
        .to_string();
    let zip_name = format!("{}.zip", folder_name);

    let zip_bytes = tokio::task::spawn_blocking({
        let fp = folder_path.clone();
        let fn_ = folder_name.clone();
        move || zip_directory(&fp, &fn_)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    let file_count = count_dir_files(&folder_path);
    let size = zip_bytes.len() as u64;
    let preview = format!(
        "{} ({} archivos, {})",
        folder_name,
        file_count,
        human_size(size)
    );

    let id = uuid::Uuid::new_v4().to_string();
    let created_at = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    let zip_path =
        temp_store::write_item_bytes(&id, &zip_name, &zip_bytes).map_err(|e| e.to_string())?;

    let item = ContentItem {
        id: id.clone(),
        content_type: fenix_hub_core::content::ContentType::Folder,
        preview,
        size_bytes: size,
        mime_type: Some("application/zip".to_string()),
        file_name: Some(zip_name),
        data: ContentData::FilePath(zip_path),
        created_at,
    };

    temp_store::write_item_meta(&item, "bytes").ok();
    let dto = ContentItemDto::from(&item);
    state
        .local_content
        .write()
        .await
        .insert(item.id.clone(), item);
    evict_fifo(&state).await;
    Ok(Some(dto))
}

#[tauri::command]
pub async fn extract_folder(id: String, state: State<'_, HubState>) -> Result<bool, String> {
    let content = state.local_content.read().await;
    let item = content.get(&id).ok_or("Content not found")?;

    let zip_path = match &item.data {
        ContentData::FilePath(p) => p.clone(),
        _ => return Err("Not a folder item".to_string()),
    };

    let folder_stem = item
        .file_name
        .as_deref()
        .and_then(|n| std::path::Path::new(n).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("carpeta");

    let Some(dest) = rfd::FileDialog::new()
        .set_title(format!("Extraer \"{}\" en…", folder_stem))
        .pick_folder()
    else {
        return Ok(false);
    };
    drop(content);

    let zip_bytes = std::fs::read(&zip_path).map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || extract_zip(&zip_bytes, &dest))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;

    Ok(true)
}

fn zip_directory(source: &std::path::Path, _base_name: &str) -> anyhow::Result<Vec<u8>> {
    use std::io::Write;
    let buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(buf);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    for entry in walkdir::WalkDir::new(source)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        let relative = match path.strip_prefix(source.parent().unwrap_or(source)) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let name = relative.to_string_lossy().replace('\\', "/");
        if name.is_empty() {
            continue;
        }
        if path.is_dir() {
            zip.add_directory(format!("{}/", name), options)?;
        } else {
            zip.start_file(&name, options)?;
            zip.write_all(&std::fs::read(path)?)?;
        }
    }

    Ok(zip.finish()?.into_inner())
}

fn extract_zip(bytes: &[u8], dest: &std::path::Path) -> anyhow::Result<()> {
    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor)?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        // The archive comes from another device: nothing may land outside `dest`.
        let Some(relative) = file.enclosed_name() else {
            anyhow::bail!("Unsafe path in archive (entry {i})");
        };
        let out_path = dest.join(relative);
        if file.is_dir() {
            std::fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::io::copy(&mut file, &mut std::fs::File::create(&out_path)?)?;
        }
    }
    Ok(())
}

fn count_dir_files(path: &std::path::Path) -> usize {
    walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .count()
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{} B", bytes);
    }
    if bytes < 1024 * 1024 {
        return format!("{:.1} KB", bytes as f64 / 1024.0);
    }
    if bytes < 1024 * 1024 * 1024 {
        return format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0));
    }
    format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn is_text_mime(mime: Option<&str>, file_name: &str) -> bool {
    if let Some(m) = mime {
        if m.starts_with("text/") {
            return true;
        }
        // application/json, application/xml, application/javascript, etc.
        if matches!(
            m,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/typescript"
                | "application/toml"
                | "application/yaml"
        ) {
            return true;
        }
    }
    // Fallback: check extension for common text formats mime_guess might miss
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(
        ext.as_str(),
        "md" | "txt"
            | "rs"
            | "py"
            | "js"
            | "ts"
            | "jsx"
            | "tsx"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "css"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "go"
            | "java"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "swift"
            | "kt"
            | "kts"
            | "lua"
            | "vim"
            | "conf"
            | "ini"
            | "env"
            | "gitignore"
            | "log"
            | "csv"
            | "sql"
    )
}

/// Resize the hub window from Rust (bypasses `resizable: false` JS restriction).
#[tauri::command]
pub fn resize_hub(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("hub") {
        windowing::resize_hub_window(&win, width, height).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Close the hub window cleanly from JS: unannounce, stop server, destroy window.
/// History is intentionally kept (FIFO persists across sessions).
#[tauri::command]
pub fn open_settings(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("settings") {
        // Restore from minimized state before showing
        win.unminimize().ok();
        win.set_resizable(false).ok();
        win.set_maximizable(false).ok();
        win.set_minimizable(false).ok();
        win.set_size(tauri::LogicalSize::new(560.0, 560.0)).ok();
        win.show().ok();
        win.set_focus().ok();
        return Ok(());
    }
    // Recreate if the window was previously hidden/destroyed.
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "settings")
        .cloned()
        .ok_or("Settings window config not found")?;
    let win = tauri::WebviewWindowBuilder::from_config(&app, &config)
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?;
    // Hide instead of destroy on close so re-open is instant and doesn't recreate.
    let win_ref = win.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            win_ref.hide().ok();
        }
    });
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::GtkWindowExt;
        if let Ok(gtk_win) = win.gtk_window() {
            gtk_win.set_type_hint(gtk::gdk::WindowTypeHint::Normal);
        }
    }
    win.set_resizable(false).ok();
    win.set_maximizable(false).ok();
    win.set_minimizable(false).ok();
    win.set_size(tauri::LogicalSize::new(560.0, 560.0)).ok();
    win.show().ok();
    win.set_focus().ok();
    Ok(())
}

/// Hides the settings window (user clicked the custom close button).
#[tauri::command]
pub fn close_settings(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("settings") {
        win.hide().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Shows a native confirmation dialog before a destructive reset.
/// Returns true if the user confirmed.
#[tauri::command]
pub async fn confirm_reset() -> Result<bool, String> {
    let result = tokio::task::spawn_blocking(|| {
        rfd::MessageDialog::new()
            .set_title("¿Eliminar todos los datos?")
            .set_description("Se eliminarán la identidad, el historial y la caché de este dispositivo. Esta acción no se puede deshacer.")
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show()
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(matches!(result, rfd::MessageDialogResult::Ok))
}

#[tauri::command]
pub async fn close_hub_window(app: AppHandle, state: State<'_, HubState>) -> Result<(), String> {
    stop_active_shares(state.inner()).await;
    if let Some(win) = app.get_webview_window("hub") {
        win.destroy().map_err(|e| e.to_string())?;
    }
    tracing::info!("Hub closed via command");
    Ok(())
}

fn transfer_path(item: &ContentItem) -> Option<String> {
    match &item.data {
        ContentData::FilePath(path) => Some(path.to_string_lossy().to_string()),
        _ => None,
    }
}

fn compact_announcement_for_mdns(mut announcement: Announcement) -> Announcement {
    if announcement_size(&announcement) <= MAX_ANNOUNCEMENT_BYTES {
        return announcement;
    }

    let fallback_preview = announcement_preview_fallback(&announcement);
    if announcement.preview != fallback_preview {
        announcement.preview = fallback_preview;
    }
    if announcement_size(&announcement) <= MAX_ANNOUNCEMENT_BYTES {
        return announcement;
    }

    if let Some(file_name) = announcement
        .file_name
        .clone()
        .filter(|name| name.chars().count() > MAX_ANNOUNCEMENT_FILE_NAME_CHARS)
    {
        announcement.file_name = Some(truncate_utf8_bytes(
            &file_name,
            MAX_ANNOUNCEMENT_FILE_NAME_CHARS,
        ));
    }
    if announcement_size(&announcement) <= MAX_ANNOUNCEMENT_BYTES {
        return announcement;
    }

    announcement.mime_type = None;
    if announcement_size(&announcement) <= MAX_ANNOUNCEMENT_BYTES {
        return announcement;
    }

    // Calculate the byte budget for the preview in one pass.
    let current_size = announcement_size(&announcement);
    if current_size > MAX_ANNOUNCEMENT_BYTES {
        let over_by = current_size - MAX_ANNOUNCEMENT_BYTES;
        let preview_bytes = announcement.preview.len();
        let target_bytes = preview_bytes
            .saturating_sub(over_by + 16) // 16 bytes safety margin
            .max(MIN_ANNOUNCEMENT_PREVIEW_CHARS * 2);
        announcement.preview = truncate_utf8_bytes(&announcement.preview, target_bytes);
    }
    if announcement_size(&announcement) <= MAX_ANNOUNCEMENT_BYTES {
        return announcement;
    }

    announcement.file_name = None;
    if announcement_size(&announcement) <= MAX_ANNOUNCEMENT_BYTES {
        return announcement;
    }

    announcement.preview = announcement_kind_label(&announcement.content_type).to_string();
    announcement
}

fn announcement_size(announcement: &Announcement) -> usize {
    serde_json::to_vec(announcement)
        .map(|payload| payload.len())
        .unwrap_or(usize::MAX)
}

fn announcement_preview_fallback(announcement: &Announcement) -> String {
    match announcement.content_type {
        fenix_hub_core::content::ContentType::Text => {
            truncate_utf8_bytes(&announcement.preview, MAX_ANNOUNCEMENT_FILE_NAME_CHARS)
        }
        fenix_hub_core::content::ContentType::Image => announcement
            .file_name
            .as_deref()
            .map(|name| format!("Imagen: {}", truncate_utf8_bytes(name, 48)))
            .unwrap_or_else(|| "Imagen lista para descargar".to_string()),
        fenix_hub_core::content::ContentType::File => announcement
            .file_name
            .as_deref()
            .map(|name| format!("Archivo: {}", truncate_utf8_bytes(name, 48)))
            .unwrap_or_else(|| "Archivo listo para descargar".to_string()),
        fenix_hub_core::content::ContentType::Folder => announcement
            .file_name
            .as_deref()
            .map(|name| format!("Carpeta: {}", truncate_utf8_bytes(name, 48)))
            .unwrap_or_else(|| "Carpeta lista para descargar".to_string()),
    }
}

/// Delete all files in the peer received cache (~/.cache/fenix-hub/received/).
#[tauri::command(async)]
pub fn clear_received_cache() -> Result<(), String> {
    let dir = received_cache_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Delete all FenixHub data: clipboard history, identity, and received cache.
/// The app should be restarted or the window closed after this.
#[tauri::command]
pub async fn reset_all_data(state: State<'_, HubState>) -> Result<(), String> {
    // Clear in-memory clipboard
    {
        let mut store = state.local_content.write().await;
        store.clear();
    }
    // Remove clipboard dir on disk
    if let Ok(clipboard_dir) = dirs::cache_dir()
        .ok_or("no cache dir")
        .map(|d| d.join("fenix-hub").join("clipboard"))
    {
        if clipboard_dir.exists() {
            std::fs::remove_dir_all(&clipboard_dir).ok();
        }
    }
    // Remove received cache
    {
        let received_dir = received_cache_dir();
        if received_dir.exists() {
            std::fs::remove_dir_all(&received_dir).ok();
        }
    }
    // Remove identity
    if let Ok(config_dir) = dirs::config_dir()
        .ok_or("no config dir")
        .map(|d| d.join("fenix-hub"))
    {
        if config_dir.exists() {
            std::fs::remove_dir_all(&config_dir).ok();
        }
    }
    Ok(())
}

fn announcement_kind_label(content_type: &fenix_hub_core::content::ContentType) -> &'static str {
    match content_type {
        fenix_hub_core::content::ContentType::Text => "Texto",
        fenix_hub_core::content::ContentType::Image => "Imagen",
        fenix_hub_core::content::ContentType::File => "Archivo",
        fenix_hub_core::content::ContentType::Folder => "Carpeta",
    }
}

/// Structured firewall status returned to the frontend.
#[derive(Debug, Clone, Serialize)]
pub struct FirewallStatus {
    pub active: bool,
    pub rule_present: bool,
    /// "ufw", "nftables", "iptables", or "none"
    pub firewall_type: String,
    pub port: u16,
}

/// Checks the firewall off the request path and tells the frontend if the rule
/// is missing. On Windows this runs PowerShell (several seconds on a slow disk),
/// so publishing must never wait for it.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn spawn_firewall_check(app: AppHandle, port: u16) {
    tauri::async_runtime::spawn_blocking(move || {
        let status = desktop_firewall_status(port);
        tracing::info!(
            "Firewall status: active={} rule_present={} type={}",
            status.active,
            status.rule_present,
            status.firewall_type,
        );
        if status.active && !status.rule_present {
            let _ = app.emit("firewall-blocked", &status);
        }
    });
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn desktop_firewall_status(port: u16) -> FirewallStatus {
    #[cfg(target_os = "linux")]
    {
        return linux_firewall_status(port);
    }

    #[cfg(target_os = "windows")]
    {
        return windows_firewall_status(port);
    }
}

/// On Linux: detect whether a firewall is active and whether an allow-rule for
/// `port` already exists. Returns a `FirewallStatus` the frontend can act on.
#[cfg(target_os = "linux")]
fn linux_firewall_status(port: u16) -> FirewallStatus {
    let port_str = port.to_string();

    // ── ufw ──────────────────────────────────────────────────────────────────
    let ufw_output = std::process::Command::new("ufw")
        .arg("status")
        .output()
        .ok();
    if let Some(ref out) = ufw_output {
        let text = String::from_utf8_lossy(&out.stdout);
        if text.contains("Status: active") {
            let rule_present = text.contains(&format!("{port}/tcp"))
                || text.contains(&format!("{port} "))
                || text.contains(&port_str);
            return FirewallStatus {
                active: true,
                rule_present,
                firewall_type: "ufw".to_string(),
                port,
            };
        }
    }

    // ── nftables (systemd service) ────────────────────────────────────────────
    let nft_active = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", "nftables"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if nft_active {
        let rule_present = std::process::Command::new("nft")
            .args(["list", "ruleset"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&port_str))
            .unwrap_or(false);
        return FirewallStatus {
            active: true,
            rule_present,
            firewall_type: "nftables".to_string(),
            port,
        };
    }

    // ── iptables fallback ─────────────────────────────────────────────────────
    let iptables_out = std::process::Command::new("iptables")
        .args(["-L", "INPUT", "-n"])
        .output()
        .ok();
    if let Some(ref out) = iptables_out {
        let text = String::from_utf8_lossy(&out.stdout);
        // >3 lines = real rules present beyond the default header
        if text.lines().count() > 3 {
            let rule_present = text.contains(&format!("dpt:{port}")) || text.contains(&port_str);
            return FirewallStatus {
                active: true,
                rule_present,
                firewall_type: "iptables".to_string(),
                port,
            };
        }
    }

    FirewallStatus {
        active: false,
        rule_present: true,
        firewall_type: "none".to_string(),
        port,
    }
}

/// On Windows: detect whether Defender Firewall is enabled and whether an
/// inbound allow rule exists for the local TCP port.
#[cfg(target_os = "windows")]
fn windows_firewall_status(port: u16) -> FirewallStatus {
    let (profiles_enabled, _) = windows_script_lines(
        "Get-NetFirewallProfile -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Enabled",
    );
    let active = profiles_enabled
        .iter()
        .any(|line| line.trim().eq_ignore_ascii_case("true"));

    let rule_query = format!(
        "Get-NetFirewallRule -Enabled True -Direction Inbound -Action Allow -ErrorAction SilentlyContinue | \
Get-NetFirewallPortFilter -ErrorAction SilentlyContinue | \
Where-Object {{ $_.Protocol -eq 'TCP' -and ($_.LocalPort -eq '{port}' -or $_.LocalPort -eq 'Any') }} | \
Select-Object -First 1 | ForEach-Object {{ 'present' }}"
    );
    let (rule_lines, _) = windows_script_lines(&rule_query);
    let rule_present = !active || rule_lines.iter().any(|line| line.trim() == "present");

    FirewallStatus {
        active,
        rule_present,
        firewall_type: "windows_defender".to_string(),
        port,
    }
}

#[cfg(target_os = "windows")]
fn windows_script_output(script: &str) -> Result<std::process::Output, String> {
    let mut command = std::process::Command::new("powershell");
    command.creation_flags(CREATE_NO_WINDOW).args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);
    command.output().map_err(|e| e.to_string())
}

/// Returns the current firewall status for the content-server port.
/// Frontend calls this to decide whether to show the firewall setup dialog.
/// Uses the fixed default port — the server always prefers 7473.
#[tauri::command(async)]
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub fn check_firewall_status() -> FirewallStatus {
    desktop_firewall_status(fenix_hub_core::server::DEFAULT_SERVER_PORT)
}

/// Asks polkit (pkexec) to add a firewall allow-rule for `port`/tcp.
/// Tries ufw first, falls back to iptables.
/// Returns Ok(true) if the rule was added, Ok(false) if pkexec was cancelled by the user.
#[tauri::command(async)]
#[cfg(target_os = "linux")]
pub fn request_firewall_allow(port: u16) -> Result<bool, String> {
    // Try ufw via pkexec
    if which_exists("ufw") {
        let status = std::process::Command::new("pkexec")
            .args(["ufw", "allow", &format!("{port}/tcp")])
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            tracing::info!("ufw rule added for port {port}/tcp via pkexec");
            return Ok(true);
        }
        // exit code 126 = user cancelled polkit dialog
        if status.code() == Some(126) {
            return Ok(false);
        }
    }

    // Fallback: iptables via pkexec
    let iptables_bin = ["/usr/sbin/iptables", "/sbin/iptables", "iptables"]
        .iter()
        .find(|p| which_exists(p))
        .copied()
        .unwrap_or("iptables");
    let status = std::process::Command::new("pkexec")
        .args([
            iptables_bin,
            "-I",
            "INPUT",
            "-p",
            "tcp",
            "--dport",
            &port.to_string(),
            "-j",
            "ACCEPT",
        ])
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        tracing::info!("iptables rule added for port {port}/tcp via pkexec");
        return Ok(true);
    }
    if status.code() == Some(126) {
        return Ok(false);
    }
    Err(format!(
        "No se pudo añadir la regla de firewall (código {}). \
         Ejecuta manualmente: sudo iptables -I INPUT -p tcp --dport {port} -j ACCEPT",
        status.code().unwrap_or(-1)
    ))
}

/// On Windows: asks UAC to add an inbound allow rule for `port`/tcp.
/// Returns Ok(true) if added, Ok(false) if the user cancels UAC.
#[tauri::command(async)]
#[cfg(target_os = "windows")]
pub fn request_firewall_allow(port: u16) -> Result<bool, String> {
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$ruleName = 'FenixHub TCP {port}'
$argList = "advfirewall firewall add rule name=`"$ruleName`" dir=in action=allow protocol=TCP localport={port}"
try {{
  $proc = Start-Process -FilePath 'netsh.exe' -ArgumentList $argList -Verb RunAs -WindowStyle Hidden -PassThru -Wait
  if ($proc.ExitCode -eq 0) {{ exit 0 }}
  exit $proc.ExitCode
}} catch {{
  $msg = $_.Exception.Message
  if ($msg -match 'cancel') {{ exit 126 }}
  Write-Error $msg
  exit 1
}}"#,
    );

    let output = windows_script_output(&script)?;
    if output.status.success() {
        tracing::info!("Windows firewall rule added for port {port}/tcp via UAC");
        return Ok(true);
    }

    if output.status.code() == Some(126) {
        return Ok(false);
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let details = if stderr.is_empty() {
        format!("código {}", output.status.code().unwrap_or(-1))
    } else {
        stderr
    };

    Err(format!(
        "No se pudo añadir la regla de firewall en Windows ({details}). \
         Ejecuta PowerShell como administrador y usa: netsh advfirewall firewall add rule name=\"FenixHub TCP {port}\" dir=in action=allow protocol=TCP localport={port}"
    ))
}

#[cfg(target_os = "linux")]
fn which_exists(cmd: &str) -> bool {
    std::process::Command::new("which")
        .arg(cmd)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fenix_hub_core::content::ContentType;
    use fenix_hub_core::protocol::SendMode;

    #[test]
    fn compacts_large_image_announcement_for_mdns() {
        let announcement = Announcement {
            protocol_version: 1,
            group_id: "g".repeat(32),
            content_id: "content-1".to_string(),
            device_name: "Pixel".to_string(),
            preview: format!("data:image/jpeg;base64,{}", "A".repeat(4096)),
            content_type: ContentType::Image,
            size_bytes: 42,
            file_name: Some("camera-roll-photo.jpg".to_string()),
            mime_type: Some("image/jpeg".to_string()),
            send_mode: SendMode::Broadcast {},
            created_at: 1,
            port: 8765,
            gone: false,
        };

        let compacted = compact_announcement_for_mdns(announcement);
        assert!(announcement_size(&compacted) <= MAX_ANNOUNCEMENT_BYTES);
        assert!(!compacted.preview.starts_with("data:image"));
    }

    #[test]
    fn accepts_plain_clipboard_text() {
        assert_eq!(
            clipboard_text_if_valid("hola mundo\n".to_string()).as_deref(),
            Some("hola mundo")
        );
    }

    #[test]
    fn rejects_png_bytes_read_as_text() {
        let lossy_png = "\u{fffd}PNG\r\n\u{1a}\n\0\0\0\rIHDR\0\0\0\u{fffd}".to_string();
        assert!(clipboard_text_if_valid(lossy_png).is_none());
    }

    #[test]
    fn folders_survive_the_zip_round_trip() {
        let base = std::env::temp_dir().join(format!("fenix-hub-zip-{}", uuid::Uuid::new_v4()));
        let source = base.join("cosas");
        std::fs::create_dir_all(source.join("dentro")).unwrap();
        std::fs::write(source.join("a.txt"), b"a").unwrap();
        std::fs::write(source.join("dentro").join("ñ.txt"), b"b").unwrap();
        let bytes = zip_directory(&source, "cosas").unwrap();
        let out = base.join("out");
        std::fs::create_dir_all(&out).unwrap();
        extract_zip(&bytes, &out).unwrap();
        assert_eq!(std::fs::read(out.join("cosas/a.txt")).unwrap(), b"a");
        assert_eq!(std::fs::read(out.join("cosas/dentro/ñ.txt")).unwrap(), b"b");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn an_archive_cannot_write_outside_the_chosen_folder() {
        use std::io::Write;
        let base = std::env::temp_dir().join(format!("fenix-hub-zip-{}", uuid::Uuid::new_v4()));
        let out = base.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("../fuera.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        // Rejected or kept inside, but never next to the folder.
        let _ = extract_zip(&bytes, &out);
        assert!(!base.join("fuera.txt").exists());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn cached_copy_must_match_the_announced_size() {
        let dir = std::env::temp_dir().join(format!("fenixhub-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let complete = dir.join("complete.bin");
        let truncated = dir.join("truncated.bin");
        std::fs::write(&complete, b"0123456789").expect("write");
        std::fs::write(&truncated, b"01234").expect("write");

        assert!(cached_copy_is_complete(&complete, 10));
        assert!(!cached_copy_is_complete(&truncated, 10));
        assert!(!cached_copy_is_complete(&dir.join("missing.bin"), 10));

        assert_eq!(
            peer_cache_part_path(std::path::Path::new("/tmp/a.bin")),
            std::path::PathBuf::from("/tmp/a.bin.part")
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn detects_image_mime_from_magic_bytes() {
        assert_eq!(
            image_mime_from_magic(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
            Some("image/png")
        );
        assert_eq!(
            image_mime_from_magic(&[0xff, 0xd8, 0xff, 0xe0]),
            Some("image/jpeg")
        );
        assert_eq!(image_mime_from_magic(b"GIF89a...."), Some("image/gif"));
        assert_eq!(image_mime_from_magic(b"RIFFxxxxWEBP"), Some("image/webp"));
    }
}

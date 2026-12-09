use serde::Serialize;
/// mDNS discovery wiring for Tauri.
///
/// Starts the discovery loop and forwards DaemonEvents as Tauri events
/// so the frontend can react in real time.
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, RwLock};

use crate::windowing;
use fenix_hub_core::identity::GroupIdentity;
use fenix_hub_core::protocol::Announcement;
use fenix_hub_daemon::daemon::DaemonEvent;
use fenix_hub_daemon::mdns::{start_discovery, start_presence_discovery};
use fenix_hub_daemon::peer_tracker::{PeerTracker, DEFAULT_GONE_GRACE};

/// How often pending removals are checked against their grace period.
const PEER_SWEEP_INTERVAL: Duration = Duration::from_millis(500);

/// Tauri event payloads (must be Serialize for emit)

#[derive(Clone, Serialize)]
pub struct PeerContentPayload {
    pub announcement: Announcement,
    pub peer_ip: String, // IpAddr as string for JSON
}

#[derive(Clone, Serialize)]
pub struct PeerGonePayload {
    pub content_id: String,
    pub device_name: String,
}

/// Drops a peer card from the store and tells the frontend.
async fn emit_peer_gone(
    app: &AppHandle,
    peer_store: &Arc<RwLock<std::collections::HashMap<String, (Announcement, IpAddr)>>>,
    content_id: String,
) {
    // Resolve device_name from the peer store before removing, because the
    // mDNS daemon sends an empty device_name on implicit removals.
    let resolved_name = peer_store
        .read()
        .await
        .get(&content_id)
        .map(|(ann, _)| ann.device_name.clone())
        .unwrap_or_default();
    peer_store.write().await.remove(&content_id);
    if let Some(win) = app.get_webview_window("hub") {
        let _ = win.emit(
            "peer-content-gone",
            PeerGonePayload {
                content_id,
                device_name: resolved_name,
            },
        );
    }
}

/// Start the discovery loop and bridge events to the Tauri frontend.
/// Call this once on app setup after identity is loaded.
pub fn start(
    app: AppHandle,
    mdns: mdns_sd::ServiceDaemon,
    identity: Arc<GroupIdentity>,
    peer_store: Arc<RwLock<std::collections::HashMap<String, (Announcement, IpAddr)>>>,
) {
    let (tx, mut rx) = mpsc::channel::<DaemonEvent>(64);

    if let Err(e) = start_discovery(mdns.clone(), identity.group_id(), tx.clone()) {
        tracing::error!("Failed to start mDNS discovery: {}", e);
        return;
    }

    if let Err(e) = start_presence_discovery(mdns, identity.group_id(), tx) {
        tracing::warn!("Failed to start presence discovery: {}", e);
        // non-fatal — content discovery still works
    }

    // Collect local IPs once to filter self-announcements.
    let local_ips: std::collections::HashSet<IpAddr> = {
        let mut set = std::collections::HashSet::new();
        if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
            for (_, ip) in ifaces {
                set.insert(ip);
            }
        }
        // Always include the LAN IP from network helper as extra safety net
        if let Some(lan) = crate::network::local_ipv4() {
            set.insert(IpAddr::V4(lan));
        }
        tracing::debug!("Self-filter IPs: {:?}", set);
        set
    };
    let own_device_name = identity.device_name.clone();

    tauri::async_runtime::spawn(async move {
        let mut tracker = PeerTracker::new(DEFAULT_GONE_GRACE);
        let mut sweeper = tokio::time::interval(PEER_SWEEP_INTERVAL);

        loop {
            let event = tokio::select! {
                event = rx.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
                // Resolve the grace period of pending removals.
                _ = sweeper.tick() => {
                    for content_id in tracker.poll(Instant::now()) {
                        emit_peer_gone(&app, &peer_store, content_id).await;
                    }
                    continue;
                }
            };

            match event {
                DaemonEvent::PeerContentAvailable {
                    announcement,
                    peer_ip,
                } => {
                    // Skip self — filter by both IP and device name
                    if local_ips.contains(&peer_ip) || announcement.device_name == own_device_name {
                        tracing::debug!(
                            "Skipping own announcement for {}",
                            announcement.content_id
                        );
                        continue;
                    }
                    let id = announcement.content_id.clone();
                    // A re-announce inside the grace window rescues the card:
                    // nothing is removed and the user never sees a blink.
                    tracker.available(&id, Instant::now());
                    peer_store
                        .write()
                        .await
                        .insert(id.clone(), (announcement.clone(), peer_ip));
                    let payload = PeerContentPayload {
                        announcement,
                        peer_ip: peer_ip.to_string(),
                    };
                    if let Some(win) = app.get_webview_window("hub") {
                        if let Err(e) = win.emit("peer-content-available", &payload) {
                            tracing::error!("failed to emit peer-content-available: {}", e);
                        } else {
                            tracing::info!("emitted peer-content-available for {}", id);
                        }
                    } else {
                        tracing::warn!(
                            "hub window not found, dropping peer-content-available for {}",
                            id
                        );
                    }
                }
                DaemonEvent::PeerContentGone {
                    content_id,
                    device_name,
                    explicit,
                } => {
                    // The emitter said it stopped: drop the card now. A plain
                    // mDNS removal gets the grace period so a lost heartbeat or
                    // a re-announce cycle does not make the card blink.
                    match tracker.gone(&content_id, explicit, Instant::now()) {
                        Some(content_id) => {
                            emit_peer_gone(&app, &peer_store, content_id).await;
                        }
                        None => {
                            tracing::debug!(
                                "peer content {content_id} removal pending grace period{}",
                                if device_name.is_empty() {
                                    String::new()
                                } else {
                                    format!(" (device {device_name})")
                                }
                            );
                        }
                    }
                }
                DaemonEvent::DirectNotifyReceived {
                    announcement,
                    peer_ip,
                } => {
                    if local_ips.contains(&peer_ip) || announcement.device_name == own_device_name {
                        continue;
                    }
                    let id = announcement.content_id.clone();
                    peer_store
                        .write()
                        .await
                        .insert(id, (announcement.clone(), peer_ip));
                    let _ = windowing::show_or_create_hub_window(&app);
                    let _ = app.emit(
                        "direct-notify-received",
                        PeerContentPayload {
                            announcement,
                            peer_ip: peer_ip.to_string(),
                        },
                    );
                }
                DaemonEvent::PeerOnline { device_name } => {
                    let _ = app.emit("peer-online", &device_name);
                }
                DaemonEvent::PeerOffline { device_name } => {
                    let _ = app.emit("peer-offline", &device_name);
                }
            }
        }
    });
}

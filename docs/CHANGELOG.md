# Changelog

## 0.4.2 — history survives a restart (2026-12-10)

### Desktop (Windows + Linux + macOS)
- Fixed the hub coming back empty after closing the app: images and files were saved under one id and their metadata under another, so they were skipped on startup. Items saved by older versions are recovered.
- Deleting an item, or pushing it out of the 25-item history, now also deletes its file from disk. Files left behind by older versions go away the next time you add something.
- Folders keep being folders after a restart.
- Images dragged from the file manager show their thumbnail, like pasted ones.
- Security: `zip` updated to 9.x, and extracting a received folder can no longer write outside the chosen one.
- Files pulled from another device no longer fail on the first download, and stay in the history when the received cache is cleaned.

### Android
- Service discovery resolves without blocking or duplicating, and the announcement is withdrawn when you stop publishing.

## 0.3.10 — desktop unpublish cleanup + Apple release notes (2026-07-10)

### Desktop (Windows + Linux + macOS)
- Fixed desktop publish cleanup so content announcements actually disappear when you stop publishing.
- Synced desktop local/published state so the UI stops showing stale broadcast traces after an item is unpublished or evicted.
- Added macOS release artifacts to the GitHub Actions release matrix.

### Release / docs
- Release notes now call out the current platform status instead of shipping the generic placeholder text.
- Documented macOS and iOS as experimental Apple integrations: macOS builds are unsigned/unnotarized test artifacts, and iOS is still an Xcode-driven experimental path.

## 0.3.7 — desktop direct-mode cleanup + Linux icon fix (2026-05-22)

### Desktop (Linux + Windows)
- Removed the unsupported "Directo" action from the desktop hub UI.
- Refreshed Linux app packaging icons so the bundled app uses the real FenixHub logo instead of the placeholder blue square.

### Release
- Version bumped to `0.3.7` across desktop frontend, Tauri, and Android metadata.

## 0.3.4 — passphrase visibility + Android overlay drop (2026-04-26)

### Desktop + Android
- Added click-to-toggle passphrase visibility controls, hidden by default, on setup and identity change fields.

### Android
- Fixed FAB plus icon centering.
- Added drag/drop handling for the overlay WebView: dropped text/URI clip data is imported into the local hub and the overlay refreshes.

## 0.3.3 — desktop identity fallback (2026-04-25)

### Desktop
- Fixed startup showing first-run setup after identity metadata was loaded.
- Added a local key fallback in `identity.json` and identity profiles when Windows keyring storage does not return the saved group key during dev/hot-reload or restart.

### Packaging / release
- Version bumped to `0.3.3` across desktop frontend, Tauri, and Android.

## 0.3.2 — Android discovery + encrypted prefs recovery (2026-04-25)

### Android
- Fixed NSD discovery rejecting valid `_fenixhub._tcp` services when Android normalizes `serviceType` with different dot/domain variants.
- Disabled Android Auto Backup for the app because encrypted prefs cannot be restored reliably without the original Android Keystore key.
- Added recovery for unreadable encrypted settings: local identity storage is reset cleanly and the app shows a setup-facing toast instead of silently drifting into a bad state.

### Packaging / release
- Version bumped to `0.3.2` across desktop frontend, Tauri, and Android.

## 0.3.1 — desktop parity + Android permission flow + release pipeline (2026-04-18)

### Desktop (Windows + Linux)
- Firewall guard parity on both platforms:
    - `firewall-blocked` warning event now emitted on Windows and Linux when inbound rule is missing.
    - Native `check_firewall_status` + `request_firewall_allow` commands enabled on both.
    - Windows path uses Defender Firewall + UAC flow; Linux keeps `ufw`/`iptables` + `pkexec` flow.
- Frontend firewall modal generalized for desktop (Windows/Linux) with OS-specific manual command hints.

### Android
- Runtime permissions are now requested proactively from setup/profile/direct entry points:
    - setup identity
    - update identity
    - activate identity profile
    - start direct sender/receiver
    - accept direct invite
- Overlay permission is now opened immediately during identity flows if missing.

### Packaging / release
- Version bumped to `0.3.1` across desktop frontend, Tauri, and Android.
- Windows release binaries are distributed with a proprietary installer maintained outside this repository.

## 0.2.7 — experimental Windows native drop interception (2026-04-13)

### Windows — experimental ⚠️ **(no testeada)**
- Custom `IDropTarget` COM interceptor registered on WebView2 child HWND (`Chrome_RenderWidgetHostHWND`)
- Disables WebView2 external drop via `SetAllowExternalDrop(false)` on `ICoreWebView2Controller4` (raw COM QI)
- Extracts `CF_HDROP` (real filesystem files) and `CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS` (virtual files: Outlook attachments, cloud-drive shells, ZIP viewers)
- Virtual files saved to `%TEMP%/fenix-hub-drag/` with timestamp deduplication
- Frontend notified via `fenix://drag-received` event with `{ paths, source }`
- **Estado:** implementación completa, compila limpio, sin pruebas reales de uso

---

## 0.2.6 — overlay UX + drag-drop + FNX2 parsing (2026-04-13)

### Android overlay
- Replaced header button row with 2×2 grid; added "open app" shortcut
- Fixed X-button tap zone: was firing on wrong side after snap
- Fixed grey rectangle artifact around circular bubble (WebView software layer)
- Overlay starts expanded on first show; slide-in animation still plays

### Desktop
- Fixed `dragDropEnabled` — large files (>64 MB) from Explorer now work
- Drop handling fully migrated to `onDragDropEvent`; HTML5 handler covers browser-sourced files

### Protocol
- Fixed FNX2 v2 stream parsing bug: bytes after 29-byte header in first TCP chunk were discarded,
  causing AES-GCM auth failure on every download from Android peers

---

## 0.2.3 — docs + branding + AGPL (2026-04-12)

- Docs reorganized to `docs/`
- License: AGPL-3.0-only
- Version bump to 0.2.3

---

## 0.2.2 — near mode base + FNX2 Android (2026-04-10)

### Near mode (BLE + Wi-Fi Direct)
- Android: `BleIdentityController` for nearby identity advertising/scanning
- Android: `WifiDirectController` for Wi-Fi Direct peer discovery
- Both integrated into service lifecycle
- `get_transport_hardware` snapshot command on Android and desktop

### Security / protocol
- Android decodes FNX2 v2 (`X-FenixHub-Encrypted: 2`) with per-chunk AES-GCM
- zstd decompression in FNX2 Android decode
- Canonical HMAC signature test vector aligned Rust/Kotlin
- Cross-platform parity tests: canonical vector + FNX2 v2 round-trips

---

## 0.2.1 — security hardening cross-platform (2026-04-10)

### Auth + anti-replay
- Canonical request signature: `method + path + group_id + timestamp + nonce + SHA256(body)`
- New headers: `X-FenixHub-Timestamp`, `X-FenixHub-Nonce`, `X-FenixHub-Body-Sha256`
- Time window + unique nonce verification on Rust server and Android
- Nonce cache for replay blocking within acceptance window

### Identity + keys
- `group_id` derived with dedicated HKDF context (`fenixhub-v2-group-id`)
- Minimum passphrase complexity policy on desktop and Android

### Lifecycle
- Publication guard: auto-stop after TTL (10 min) in active session
- Network guard: publication stops if LAN IP changes during active session

---

## 0.2.0 — UX + identity/profiles + compression (2026-04-10)

### UX
- Hub locked to two valid sizes: pill (280×34) and expanded (820×185)
- Settings window redesigned; explicit X button
- Zoom disabled (Ctrl+/-/0, Ctrl+wheel)

### Settings / identity
- Hot-reload of name and device type
- Group/identity change without clearing cache
- Profile support: list, save, activate, delete
- Transport capabilities shown in settings: LAN / BLE / Wi-Fi Direct

### Protocol / transfer
- zstd compression for large files (≥100 MB) where it helps
- Heuristic to skip compression for already-compressed formats
- Streaming `save as` for peer non-text content (avoids RAM spikes)
- Streaming FNX2 server and client (no full payload in memory)

---

## 0.1.x — initial builds

- Desktop Tauri v2 skeleton with mDNS, identity persistence, real content pull
- Image thumbnails, paste-to-hub, click-to-copy
- LAN encrypted transfer: text, image, file
- Android companion app: hub, overlay, drag-and-drop into overlay
- AES-256-GCM E2E encryption + HKDF key separation + Argon2id

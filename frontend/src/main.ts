import { invoke as tauriInvoke, convertFileSrc } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { listen as tauriListen } from '@tauri-apps/api/event';
import { t } from './i18n';
import './style.css';

// ── Browser/Tauri detection ───────────────────────────────────────────────────

const IS_TAURI = '__TAURI_INTERNALS__' in window;
const IS_ANDROID = navigator.userAgent.toLowerCase().includes('android');
// Native drag-out (OLE DoDragDrop) only exists on Windows. Linux goes through
// the WebView's own drag source, which delivers text/uri-list.
const IS_WINDOWS = /windows/i.test(navigator.userAgent);

async function invoke<T>(cmd: string, args?: unknown): Promise<T> {
  if (IS_TAURI) return tauriInvoke<T>(cmd, args as Record<string, unknown>);
  return mockInvoke<T>(cmd, args);
}

function listen<T>(event: string, cb: (e: { payload: T }) => void) {
  if (IS_TAURI) return tauriListen<T>(event, cb);
  return Promise.resolve(() => {});
}

function peerCommandArgs(contentId: string) {
  return {
    contentId,
    content_id: contentId,
  };
}

async function setWindowSize(w: number, h: number) {
  if (!IS_TAURI) return;
  // Use Rust command — bypasses `resizable: false` JS restriction on Windows
  await invoke('resize_hub', { width: w, height: h });
}

async function closeApp() {
  if (!IS_TAURI) return;
  // Use Rust command for reliable cleanup + destroy
  await invoke('close_hub_window');
}

// ── Mock backend ──────────────────────────────────────────────────────────────

const MOCK_LOCAL: ContentItem[] = [
  { id: 'a1', content_type: 'text',  preview: 'npm install @tauri-apps/api@2 --save', size_bytes: 38,        created_at: Date.now()/1000, file_name: null, mime_type: 'text/plain; charset=utf-8' },
  { id: 'a2', content_type: 'file',  preview: 'diseño-fenix-hub.fig',                 size_bytes: 4_400_000, created_at: Date.now()/1000 - 60, file_name: 'diseño-fenix-hub.fig', mime_type: 'application/octet-stream' },
  { id: 'a3', content_type: 'image', preview: 'screenshot-2026.png',                  size_bytes: 1_100_000, created_at: Date.now()/1000 - 120, file_name: 'screenshot-2026.png', mime_type: 'image/png' },
];

const MOCK_PEERS: PeerAnnouncement[] = [
  { group_id: 'demo', content_id: 'p1', device_name: 'Windows Laptop', preview: 'Reunión viernes 10h sala B', content_type: 'text', size_bytes: 34,     send_mode: { Broadcast: null }, created_at: Date.now()/1000, port: 0, file_name: null, mime_type: 'text/plain; charset=utf-8' },
  { group_id: 'demo', content_id: 'p2', device_name: 'Windows Laptop', preview: 'presupuesto-q2.xlsx',        content_type: 'file', size_bytes: 90_000, send_mode: { Broadcast: null }, created_at: Date.now()/1000, port: 0, file_name: 'presupuesto-q2.xlsx', mime_type: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet' },
];

let mockLocal = [...MOCK_LOCAL];
let mockPeers = [...MOCK_PEERS];
let mockPublished = new Set<string>();
let mockId = 100;
let mockIdentity: IdentityInfo = {
  device_name: 'Arch Desktop',
  group_id: 'demo',
  configured: true,
  device_type: 'desktop',
};
let mockProfiles: IdentityProfileInfo[] = [
  {
    name: 'personal',
    device_name: 'Arch Desktop',
    group_id: 'demo',
    device_type: 'desktop',
    active: true,
  },
];

async function mockInvoke<T>(cmd: string, args?: unknown): Promise<T> {
  const a = args as Record<string, unknown> | undefined;
  switch (cmd) {
    case 'get_identity': return mockIdentity as T;
    case 'get_local_content': return [...mockLocal] as T;
    case 'get_peers': return [...mockPeers] as T;
    case 'add_text_content': {
      const text = a?.text as string;
      const item: ContentItem = { id: String(mockId++), content_type: 'text', preview: text.slice(0, 80), size_bytes: text.length, created_at: Date.now()/1000, file_name: null, mime_type: 'text/plain; charset=utf-8' };
      mockLocal = [item, ...mockLocal]; return item as T;
    }
    case 'add_binary_content': {
      const args = a?.args as { file_name: string; mime_type?: string | null; preview?: string | null } | undefined;
      const item: ContentItem = {
        id: String(mockId++),
        content_type: args?.mime_type?.startsWith('image/') ? 'image' : 'file',
        preview: args?.preview || args?.file_name || 'archivo',
        size_bytes: 0,
        created_at: Date.now()/1000,
        file_name: args?.file_name ?? 'archivo',
        mime_type: args?.mime_type ?? 'application/octet-stream',
      };
      mockLocal = [item, ...mockLocal];
      return item as T;
    }
    case 'paste_clipboard_content': {
      const text = await navigator.clipboard.readText().catch(() => '');
      if (!text.trim()) return [] as T;
      const item: ContentItem = { id: String(mockId++), content_type: 'text', preview: text.slice(0, 80), size_bytes: text.length, created_at: Date.now()/1000, file_name: null, mime_type: 'text/plain; charset=utf-8' };
      mockLocal = [item, ...mockLocal];
      return [item] as T;
    }
    case 'remove_content':
      mockLocal = mockLocal.filter(i => i.id !== (a?.id as string));
      mockPublished.delete(a?.id as string); return undefined as T;
    case 'publish_content': {
      const id = (a?.args as { content_id: string })?.content_id;
      if (id) mockPublished.add(id); return undefined as T;
    }
    case 'stop_server': mockPublished.clear(); return undefined as T;
    case 'start_direct_mode_sender': return undefined as T;
    case 'accept_direct_peers': return undefined as T;
    case 'cancel_direct_mode': return undefined as T;
    case 'toggle_direct_peer': return undefined as T;
    case 'get_direct_peers': return { peers: [] } as T;
    case 'get_direct_session_state': return { discovering: false, advertising: false, ephemeral_group_id: '', peer_count: 0 } as T;
    case 'pull_peer_content': {
      const peer = mockPeers.find(p => p.content_id === (a?.content_id as string));
      const item: ContentItem = {
        id: String(mockId++),
        content_type: peer?.content_type ?? 'text',
        preview: peer?.preview ?? '',
        size_bytes: peer?.size_bytes ?? 0,
        created_at: Date.now()/1000,
        file_name: peer?.file_name ?? null,
        mime_type: peer?.mime_type ?? null,
      };
      mockLocal = [item, ...mockLocal];
      return item as T;
    }
    case 'copy_peer_content': return undefined as T;
    case 'save_peer_content_as': return { saved: true, path: 'C:\\temp\\fenixhub-mock.bin' } as T;
    case 'save_local_content_as': return { saved: true, path: 'C:\\temp\\fenixhub-local-mock.bin' } as T;
    case 'setup_identity':
      mockIdentity = {
        device_name: (a?.args as { device_name: string })?.device_name ?? 'Device',
        group_id: ((a?.args as { passphrase?: string | null })?.passphrase ? `grp-${mockId++}` : mockIdentity.group_id),
        configured: true,
        device_type: (a?.args as { device_type?: string })?.device_type ?? 'desktop',
      };
      return mockIdentity as T;
    case 'update_identity': {
      const payload = (a?.args as { passphrase?: string | null; device_name: string; device_type?: string }) || { device_name: 'Device' };
      const oldGroup = mockIdentity.group_id;
      const nextGroup = payload.passphrase ? `grp-${mockId++}` : oldGroup;
      mockIdentity = {
        device_name: payload.device_name || mockIdentity.device_name,
        group_id: nextGroup,
        configured: true,
        device_type: payload.device_type ?? mockIdentity.device_type,
      };
      return {
        identity: mockIdentity,
        group_changed: nextGroup !== oldGroup,
        requires_restart: nextGroup !== oldGroup,
      } as T;
    }
    case 'delete_identity_only': {
      mockIdentity = {
        device_name: '',
        group_id: '',
        configured: false,
        device_type: 'desktop',
      };
      return undefined as T;
    }
    case 'list_identity_profiles':
      return { profiles: mockProfiles } as T;
    case 'save_current_identity_profile': {
      const payload = (a?.args as { name: string; make_active?: boolean }) || { name: '' };
      const name = payload.name.trim();
      if (name) {
        const existing = mockProfiles.find(p => p.name === name);
        if (existing) {
          existing.device_name = mockIdentity.device_name;
          existing.group_id = mockIdentity.group_id;
          existing.device_type = mockIdentity.device_type;
        } else {
          mockProfiles.push({
            name,
            device_name: mockIdentity.device_name,
            group_id: mockIdentity.group_id,
            device_type: mockIdentity.device_type,
            active: false,
          });
        }
        if (payload.make_active) {
          mockProfiles = mockProfiles.map(profile => ({ ...profile, active: profile.name === name }));
        }
      }
      return { profiles: mockProfiles } as T;
    }
    case 'activate_identity_profile': {
      const name = ((a?.args as { name: string })?.name || '').trim();
      const selected = mockProfiles.find(profile => profile.name === name);
      if (selected) {
        mockProfiles = mockProfiles.map(profile => ({ ...profile, active: profile.name === name }));
        mockIdentity = {
          device_name: selected.device_name,
          group_id: selected.group_id,
          configured: true,
          device_type: selected.device_type,
        };
      }
      return {
        identity: mockIdentity,
        group_changed: false,
        requires_restart: true,
      } as T;
    }
    case 'delete_identity_profile': {
      const name = ((a?.args as { name: string })?.name || '').trim();
      mockProfiles = mockProfiles.filter(profile => profile.name !== name);
      if (!mockProfiles.some(profile => profile.active) && mockProfiles.length > 0) {
        mockProfiles[0].active = true;
      }
      return { profiles: mockProfiles } as T;
    }
    case 'get_transport_hardware':
      return {
        lan: true,
        lan_ip: '192.168.1.50',
        airdrop_ready: true,
        flow: 'ble_discovery_then_wifi_direct_transfer',
        ble: { supported: true, enabled: true, permissions_ready: true, adapters: ['Mock BLE Adapter'] },
        wifi_direct: { supported: true, enabled: true, permissions_ready: true, adapters: ['Mock Wi-Fi Adapter'] },
        ble_peers: [],
        wifi_direct_peers: [],
        handoff_candidates: [],
      } as T;
    case 'get_transport_capabilities':
      return { lan: true, airdrop_ready: false, flow: '', ble: { supported: false, enabled: false, permissions_ready: false, adapters: [] }, wifi_direct: { supported: false, enabled: false, permissions_ready: false, adapters: [] }, ble_peers: [], wifi_direct_peers: [], handoff_candidates: [] } as T;
    case 'confirm_reset': return true as T;
    case 'close_settings': return undefined as T;
    default: return undefined as T;
  }
}

// ── Types ─────────────────────────────────────────────────────────────────────

interface IdentityInfo   { device_name: string; group_id: string; configured: boolean; device_type: string; }
interface ContentItem    { id: string; content_type: 'text'|'image'|'file'|'folder'; preview: string; size_bytes: number; created_at: number; file_name?: string | null; mime_type?: string | null; transfer_path?: string | null; data_text?: string | null; is_published?: boolean; }
interface PeerAnnouncement { group_id: string; content_id: string; device_name: string; preview: string; content_type: 'text'|'image'|'file'|'folder'; size_bytes: number; send_mode: { Broadcast: null }|{ Direct: { target_device: string } }; created_at: number; port: number; file_name?: string | null; mime_type?: string | null; _localSrc?: string; }
interface PeerContentPayload { announcement: PeerAnnouncement; peer_ip: string; }
interface DragPayload { text?: string | null; uri_list?: string | null; }
interface NativeDragReceivedPayload { paths?: string[]; source?: string; }
interface SaveContentResult { saved: boolean; path?: string | null; }
interface UpdateIdentityResult { identity: IdentityInfo; group_changed: boolean; requires_restart: boolean; }
interface IdentityProfileInfo { name: string; device_name: string; group_id: string; device_type: string; active: boolean; }
interface ProfilesPayload { profiles: IdentityProfileInfo[]; }
interface TransportRadioDetails {
  supported: boolean;
  enabled: boolean;
  permissions_ready: boolean;
  adapters: string[];
  last_error?: string | null;
}
interface TransportCapabilities {
  lan: boolean;
  lan_ip?: string | null;
  airdrop_ready?: boolean;
  flow?: string;
  ble: TransportRadioDetails;
  wifi_direct: TransportRadioDetails;
  ble_peers?: string[];
  wifi_direct_peers?: string[];
  handoff_candidates?: string[];
}
interface PublishEndedPayload {
  content_ids: string[];
  /** `lifetime` (5-minute safety window) or `network` (LAN changed). */
  reason: string;
}
interface FirewallStatus {
  active: boolean;
  rule_present: boolean;
  firewall_type: string;
  port: number;
}

// ── State ─────────────────────────────────────────────────────────────────────

let identity: IdentityInfo | null = null;
let localContent: ContentItem[] = [];
let peerContent:  PeerAnnouncement[] = [];
let publishedIds  = new Set<string>();
let onlineDevices: string[] = [];      // devices with active content
let presenceDevices = new Set<string>(); // devices seen via presence beacon
let activeTab: 'local' | 'red' = 'local';
let collapsed = false;
let selectedDeviceType = 'desktop';
let transportCapabilities: TransportCapabilities | null = null;
const dragPayloadCache = new Map<string, DragPayload>();
let relayoutFrame = 0;
let windowRelayoutHandlersInstalled = false;
let windowModeTransitioning = false;
// Last viewport signature the hub was rendered for. A focus/visibility change
// without a size change must not rebuild the cards: doing so replaced the DOM
// node between mousedown and mouseup and the first click was lost (reported
// 2026-12-09: "hacen falta 2 clics").
let renderedLayoutSignature = '';
// While the user is pressing, re-rendering would swap the element under the
// pointer; defer it to pointerup.
let pointerInteraction = false;

const DEVICE_TYPES: { id: string; label: string; icon: () => string }[] = [
  { id: 'desktop', label: 'Desktop',  icon: () => svg(18,'0 0 20 18','<rect x="1" y="1" width="18" height="13" rx="2" stroke-width="1.5"/><line x1="6" y1="17" x2="14" y2="17" stroke-width="1.5"/><line x1="10" y1="14" x2="10" y2="17" stroke-width="1.5"/>') },
  { id: 'laptop',  label: 'Laptop',   icon: () => svg(18,'0 0 20 18','<rect x="2" y="2" width="16" height="11" rx="1.5" stroke-width="1.5"/><path d="M0,16 Q10,14 20,16" stroke-width="1.5" fill="none"/>') },
  { id: 'phone',   label: 'Android',  icon: () => svg(18,'0 0 14 20','<rect x="1" y="1" width="12" height="18" rx="3" stroke-width="1.5"/><line x1="5.5" y1="16.5" x2="8.5" y2="16.5" stroke-width="1.5"/>') },
  { id: 'tablet',  label: 'Tablet',   icon: () => svg(18,'0 0 16 20','<rect x="1" y="1" width="14" height="18" rx="2.5" stroke-width="1.5"/><line x1="6" y1="16.5" x2="10" y2="16.5" stroke-width="1.5"/>') },
  { id: 'server',  label: 'Servidor', icon: () => svg(18,'0 0 20 18','<rect x="1" y="1" width="18" height="7" rx="1.5" stroke-width="1.5"/><rect x="1" y="10" width="18" height="7" rx="1.5" stroke-width="1.5"/><circle cx="4.5" cy="4.5" r="1" fill="currentColor" stroke="none"/><circle cx="4.5" cy="13.5" r="1" fill="currentColor" stroke="none"/>') },
];

const W = 820, H = 185;
const W_PILL = 280, H_PILL = 34;

function getTargetWindowSize() {
  return collapsed
    ? { width: W_PILL, height: H_PILL }
    : { width: W, height: H };
}

async function ensureWindowMatchesState(): Promise<void> {
  if (!IS_TAURI || window.location.hash === '#settings') return;
  const { width, height } = getTargetWindowSize();
  const widthDelta = Math.abs(window.innerWidth - width);
  const heightDelta = Math.abs(window.innerHeight - height);
  if (widthDelta <= 2 && heightDelta <= 2) return;
  await setWindowSize(width, height);
}

function refreshHubLayout() {
  if (window.location.hash === '#settings') return;
  const root = document.getElementById('hub-root');
  if (!root) return;
  if (!windowModeTransitioning) {
    root.classList.toggle('collapsed', collapsed);
  }
  void root.getBoundingClientRect();
  updateHeader();

  const signature = `${window.innerWidth}x${window.innerHeight}:${collapsed ? 'pill' : 'full'}`;
  if (signature === renderedLayoutSignature) return;
  if (pointerInteraction) return;
  renderedLayoutSignature = signature;
  renderTab(activeTab);
}

function scheduleHubRelayout() {
  if (window.location.hash === '#settings') return;
  if (relayoutFrame) cancelAnimationFrame(relayoutFrame);
  relayoutFrame = requestAnimationFrame(() => {
    relayoutFrame = 0;
    void ensureWindowMatchesState()
      .catch(() => {})
      .finally(() => {
        refreshHubLayout();
        requestAnimationFrame(() => refreshHubLayout());
      });
  });
}

// ── Init ──────────────────────────────────────────────────────────────────────

async function init() {
  document.body.classList.remove('settings-mode');

  // Block browser context menu — this is a native-style app, not a webpage
  document.addEventListener('contextmenu', e => e.preventDefault());

  // Re-rendering while a button is pressed loses the click (the DOM node is
  // replaced between mousedown and mouseup). Track the press and re-layout
  // afterwards instead.
  document.addEventListener('pointerdown', () => { pointerInteraction = true; }, { passive: true, capture: true });
  const endPointerInteraction = () => {
    if (!pointerInteraction) return;
    pointerInteraction = false;
    scheduleHubRelayout();
  };
  document.addEventListener('pointerup', endPointerInteraction, { passive: true, capture: true });
  document.addEventListener('pointercancel', endPointerInteraction, { passive: true, capture: true });
  // Keep hub scale fixed: disable browser/webview zoom shortcuts and gestures.
  document.addEventListener('wheel', (event) => {
    if (event.ctrlKey || event.metaKey) event.preventDefault();
  }, { passive: false });
  document.addEventListener('keydown', (event) => {
    if (!(event.ctrlKey || event.metaKey)) return;
    if (event.key === '+' || event.key === '=' || event.key === '-' || event.key === '0') {
      event.preventDefault();
    }
  });

  // Settings window uses the same bundle but a different hash.
  if (window.location.hash === '#settings') {
    document.body.classList.add('settings-mode');
    await initSettings();
    return;
  }

  identity = await invoke<IdentityInfo>('get_identity');
  if (!identity.configured) { renderSetup(); return; }
  await loadContent();
  transportCapabilities = await loadTransportCapabilities().catch(() => null);
  renderHub();
  setupEventListeners();
}

function directModeSupported(transport: TransportCapabilities | null = transportCapabilities): boolean {
  if (!IS_ANDROID) return false;
  if (!transport) return false;
  const bleReady = !!(
    transport.ble?.supported
    && transport.ble?.enabled
    && transport.ble?.permissions_ready
  );
  const wifiReady = !!(
    transport.wifi_direct?.supported
    && transport.wifi_direct?.enabled
    && transport.wifi_direct?.permissions_ready
  );
  return bleReady && wifiReady && !!transport.airdrop_ready;
}

// ── Settings window ───────────────────────────────────────────────────────────

async function initSettings() {
  await reloadSettingsView();
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      void invoke('close_settings');
    }
  });
}

async function reloadSettingsView(feedback?: { message: string; tone: 'ok'|'warn'|'error' }) {
  identity = await invoke<IdentityInfo>('get_identity');
  const [profilesPayload, transport] = await Promise.all([
    invoke<ProfilesPayload>('list_identity_profiles').catch(() => ({ profiles: [] })),
    loadTransportCapabilities(),
  ]);
  renderSettings(profilesPayload.profiles, transport, feedback);
}

async function loadTransportCapabilities(): Promise<TransportCapabilities> {
  return invoke<TransportCapabilities>('get_transport_hardware')
    .catch(() => invoke<TransportCapabilities>('get_transport_capabilities'))
    .catch(() => ({ lan: false, airdrop_ready: false, flow: '', ble: { supported: false, enabled: false, permissions_ready: false, adapters: [] }, wifi_direct: { supported: false, enabled: false, permissions_ready: false, adapters: [] }, ble_peers: [], wifi_direct_peers: [], handoff_candidates: [] }));
}

// ── Custom dropdown (settings only) ───────────────────────────────────────────
// Replaces the OS-styled <select> popup. The native <select> stays in the DOM,
// hidden, as the source of truth: picking an option writes its value and fires
// `change`, so every reader of `select.value` keeps working unchanged.

let openDropdown: { root: HTMLElement; close: () => void } | null = null;

document.addEventListener('pointerdown', (event) => {
  if (openDropdown && !openDropdown.root.contains(event.target as Node)) openDropdown.close();
});

function enhanceSelect(select: HTMLSelectElement) {
  if (select.dataset.enhanced) return;
  select.dataset.enhanced = '1';
  select.hidden = true;
  select.tabIndex = -1;

  const uid = select.id || `dropdown-${Math.random().toString(36).slice(2, 8)}`;
  const label = escapeHtml(select.getAttribute('aria-label') || '');
  const root = document.createElement('div');
  root.className = 'dropdown';
  root.innerHTML = `
    <button type="button" class="dropdown-trigger" aria-haspopup="listbox" aria-expanded="false" aria-label="${label}">
      <span class="dropdown-value"></span>
      <span class="dropdown-chevron" aria-hidden="true">${iconChevronDown(12)}</span>
    </button>
    <div class="dropdown-list" role="listbox" id="${uid}-list" aria-label="${label}" tabindex="-1" hidden></div>`;
  select.insertAdjacentElement('afterend', root);

  const trigger = root.querySelector<HTMLButtonElement>('.dropdown-trigger')!;
  const valueEl = root.querySelector<HTMLElement>('.dropdown-value')!;
  const list = root.querySelector<HTMLElement>('.dropdown-list')!;

  const items = Array.from(select.options).map((opt, i) => {
    const item = document.createElement('div');
    item.className = 'dropdown-option';
    item.id = `${uid}-opt-${i}`;
    item.setAttribute('role', 'option');
    item.dataset.index = String(i);
    item.innerHTML = `<span class="dropdown-option-label"></span><span class="dropdown-check" aria-hidden="true">${iconCheckmark(12)}</span>`;
    item.querySelector<HTMLElement>('.dropdown-option-label')!.textContent = opt.text;
    list.appendChild(item);
    return item;
  });

  let active = -1;

  const sync = () => {
    const idx = select.selectedIndex;
    valueEl.textContent = select.options[idx]?.text ?? '';
    items.forEach((item, i) => {
      const selected = i === idx;
      item.setAttribute('aria-selected', String(selected));
      item.classList.toggle('selected', selected);
    });
    trigger.disabled = select.disabled;
  };

  const setActive = (i: number) => {
    active = i;
    items.forEach((item, j) => item.classList.toggle('active', j === i));
    if (items[i]) {
      list.setAttribute('aria-activedescendant', items[i].id);
      items[i].scrollIntoView({ block: 'nearest' });
    }
  };

  const close = (returnFocus = false) => {
    if (openDropdown?.root === root) openDropdown = null;
    root.classList.remove('open');
    list.hidden = true;
    trigger.setAttribute('aria-expanded', 'false');
    list.removeAttribute('aria-activedescendant');
    if (returnFocus) trigger.focus();
  };

  const open = () => {
    if (select.disabled || items.length === 0) return;
    if (openDropdown && openDropdown.root !== root) openDropdown.close();
    openDropdown = { root, close };
    root.classList.add('open');
    list.hidden = false;
    trigger.setAttribute('aria-expanded', 'true');
    setActive(Math.max(select.selectedIndex, 0));
    list.focus();
  };

  const choose = (i: number) => {
    const opt = select.options[i];
    if (!opt || opt.disabled) return;
    if (select.selectedIndex !== i) {
      select.selectedIndex = i;
      select.dispatchEvent(new Event('change', { bubbles: true }));
    }
    close(true);
  };

  select.addEventListener('change', sync);

  trigger.addEventListener('click', () => (root.classList.contains('open') ? close() : open()));
  trigger.addEventListener('keydown', (event) => {
    if ((event.key === 'ArrowDown' || event.key === 'ArrowUp') && !root.classList.contains('open')) {
      event.preventDefault();
      open();
    }
  });

  list.addEventListener('keydown', (event) => {
    switch (event.key) {
      case 'ArrowDown': setActive(Math.min(active + 1, items.length - 1)); break;
      case 'ArrowUp': setActive(Math.max(active - 1, 0)); break;
      case 'Home': setActive(0); break;
      case 'End': setActive(items.length - 1); break;
      case 'Enter':
      case ' ': choose(active); break;
      case 'Escape':
        // Stop here so Escape closes only the list, not the whole settings window.
        event.stopPropagation();
        close(true);
        break;
      case 'Tab': close(); return;
      default: return;
    }
    event.preventDefault();
  });

  list.addEventListener('click', (event) => {
    const item = (event.target as HTMLElement).closest<HTMLElement>('.dropdown-option');
    if (item) choose(Number(item.dataset.index));
  });
  list.addEventListener('mousemove', (event) => {
    const item = (event.target as HTMLElement).closest<HTMLElement>('.dropdown-option');
    if (item && Number(item.dataset.index) !== active) setActive(Number(item.dataset.index));
  });

  sync();
}

function enhanceSelects(scope: ParentNode) {
  scope.querySelectorAll<HTMLSelectElement>('select.settings-select').forEach(enhanceSelect);
}

// ── Settings layout helpers ───────────────────────────────────────────────────

function settingRow(label: string, hint: string, control: string): string {
  return `
    <div class="setting-row">
      <div class="setting-text">
        <span class="setting-label">${label}</span>
        <span class="setting-hint">${hint}</span>
      </div>
      <div class="setting-control">${control}</div>
    </div>`;
}

function renderSettings(
  profiles: IdentityProfileInfo[],
  transport: TransportCapabilities,
  feedback?: { message: string; tone: 'ok'|'warn'|'error' },
) {
  const app = document.getElementById('app')!;
  const selectedType = identity?.device_type || 'desktop';
  const profileOptions = profiles.map(profile =>
    `<option value="${escapeHtml(profile.name)}"${profile.active ? ' selected' : ''}>${escapeHtml(profile.name)}${profile.active ? ' · activo' : ''}</option>`
  ).join('');
  const noProfiles = profiles.length === 0;
  const bleOn = !!(transport.ble?.supported && transport.ble?.enabled);
  const wifiOn = !!(transport.wifi_direct?.supported && transport.wifi_direct?.enabled);
  const pill = (on: boolean) => `<span class="cap-pill ${on ? 'ok' : 'off'}">${on ? 'Disponible' : 'No disponible'}</span>`;

  const deviceTypeSelect = `<select id="settings-device-type" class="settings-select" aria-label="Tipo de dispositivo">
                ${DEVICE_TYPES.map(dt => `<option value="${dt.id}"${dt.id === selectedType ? ' selected' : ''}>${dt.label}</option>`).join('')}
              </select>`;
  const profileSelect = `<select id="settings-profile-select" class="settings-select" aria-label="Perfil guardado" ${noProfiles ? 'disabled' : ''}>
                ${profileOptions || '<option value="">Sin perfiles</option>'}
              </select>`;

  app.innerHTML = `
    <div class="settings-shell">
      <header class="settings-titlebar">
        <div class="settings-titlewrap">
          <div class="hub-logo" style="color:var(--accent)">${iconHub(15)}</div>
          <span class="settings-title">Ajustes de FenixHub</span>
        </div>
        <button class="btn-icon danger settings-close" id="btn-settings-close" title="Cerrar">${iconX(11)}</button>
      </header>

      <div class="settings-body">
        ${feedback ? `<div class="settings-feedback ${feedback.tone}">${escapeHtml(feedback.message)}</div>` : ''}

        <section class="settings-section">
          <h3>Identidad</h3>
          ${settingRow('Nombre del dispositivo', 'Cómo te ven los demás dispositivos',
            `<input id="settings-device-name" class="setting-input" type="text" aria-label="Nombre del dispositivo" value="${escapeHtml(identity?.device_name || '')}" placeholder="Nombre de este dispositivo" />`)}
          ${settingRow('Tipo de dispositivo', 'Icono que se muestra a los demás', deviceTypeSelect)}
          ${settingRow('Grupo (ID)', 'Los dispositivos con el mismo ID forman grupo',
            `<span class="settings-value mono settings-group-id" id="group-id-val">${identity?.group_id ?? '—'}</span>
             <button class="btn-secondary" id="btn-copy-gid">Copiar</button>`)}
          ${settingRow('Guardar nombre y tipo', 'Aplica estos dos cambios a este dispositivo',
            `<button class="btn-secondary" id="btn-apply-identity">Guardar</button>`)}
          ${settingRow('Cambiar de grupo', 'Nueva passphrase; mantiene la caché local',
            `<div class="password-field">
               <input id="settings-passphrase" type="password" aria-label="Nueva passphrase del grupo" placeholder="Nueva passphrase del grupo" autocomplete="off" />
               <button class="password-toggle" id="settings-passphrase-toggle" type="button" aria-label="Mostrar passphrase" aria-pressed="false" title="Mostrar passphrase">
                 ${iconEye(15)}
               </button>
             </div>
             <button class="btn-secondary" id="btn-change-group">Cambiar identidad</button>`)}
        </section>

        <section class="settings-section">
          <h3>Perfiles</h3>
          ${settingRow('Perfil guardado', 'Identidad que usará este dispositivo', profileSelect)}
          ${settingRow('Acciones sobre el perfil', 'Activa o elimina el perfil seleccionado',
            `<button class="btn-secondary" id="btn-activate-profile" ${noProfiles ? 'disabled' : ''}>Activar</button>
             <button class="btn-danger ghost" id="btn-delete-profile" ${noProfiles ? 'disabled' : ''}>Eliminar</button>`)}
          ${settingRow('Guardar perfil actual', 'Guarda la identidad actual con este nombre',
            `<input id="settings-profile-name" class="setting-input" type="text" aria-label="Nombre del perfil" placeholder="ej. trabajo" />
             <button class="btn-secondary" id="btn-save-profile">Guardar</button>`)}
        </section>

        <section class="settings-section">
          <h3>Transporte</h3>
          ${settingRow('LAN', `IP actual: ${escapeHtml(transport.lan_ip || 'sin enlace LAN')}`, pill(!!transport.lan))}
          ${settingRow('Bluetooth LE', `Adaptadores: ${escapeHtml((transport.ble?.adapters || []).join(', ') || 'ninguno detectado')}`, pill(bleOn))}
          ${settingRow('Wi-Fi Direct', `Adaptadores Wi-Fi: ${escapeHtml((transport.wifi_direct?.adapters || []).join(', ') || 'ninguno detectado')}`, pill(wifiOn))}
          ${settingRow('Flujo cercano', 'Orden de descubrimiento y transferencia',
            `<span class="settings-value mono">${escapeHtml(transport.flow || 'ble_discovery_then_wifi_direct_transfer')}</span>`)}
          ${settingRow('Modo AirDrop-like', 'Transferencia directa entre dispositivos',
            `<span class="settings-value ${transport.airdrop_ready ? 'ok' : ''}">${transport.airdrop_ready ? 'Listo' : 'Parcial'}</span>`)}
        </section>

        <section class="settings-section">
          <h3>Caché</h3>
          ${settingRow('Archivos recibidos', 'FIFO de 25 archivos en caché local',
            `<button class="btn-secondary" id="btn-clear-cache">Limpiar caché</button>`)}
        </section>

        <section class="settings-section danger">
          <h3>Zona de peligro</h3>
          ${settingRow('Eliminar identidad', 'Borra identidad y configuración; mantiene la caché',
            `<button class="btn-danger ghost" id="btn-delete-identity">Eliminar identidad</button>`)}
          ${settingRow('Eliminar todos los datos', 'Borra identidad, historial y caché de este dispositivo',
            `<button class="btn-danger" id="btn-reset">Eliminar todos los datos</button>`)}
        </section>
      </div>
    </div>
  `;

  enhanceSelects(app);

  document.getElementById('btn-settings-close')!.addEventListener('click', async () => {
    await invoke('close_settings');
  });
  bindPasswordToggle('settings-passphrase', 'settings-passphrase-toggle');

  document.getElementById('btn-copy-gid')?.addEventListener('click', () => {
    if (identity?.group_id) navigator.clipboard.writeText(identity.group_id);
  });

  document.getElementById('btn-apply-identity')?.addEventListener('click', async () => {
    if (!identity?.configured) {
      await reloadSettingsView({
        message: 'No hay identidad activa. Usa "Cambiar identidad" para crear una nueva.',
        tone: 'error',
      });
      return;
    }

    const deviceName = (document.getElementById('settings-device-name') as HTMLInputElement).value.trim();
    const deviceType = (document.getElementById('settings-device-type') as HTMLSelectElement).value;
    if (!deviceName) {
      await reloadSettingsView({ message: 'El nombre del dispositivo no puede estar vacío.', tone: 'error' });
      return;
    }
    const result = await invoke<UpdateIdentityResult>('update_identity', {
      args: {
        device_name: deviceName,
        device_type: deviceType,
        passphrase: null,
      },
    });
    await reloadSettingsView({
      message: result.group_changed
        ? 'Identidad actualizada. Reinicia la app para cambiar completamente de grupo.'
        : 'Nombre y tipo actualizados al instante.',
      tone: result.group_changed ? 'warn' : 'ok',
    });
  });

  document.getElementById('btn-change-group')?.addEventListener('click', async () => {
    const passphrase = (document.getElementById('settings-passphrase') as HTMLInputElement).value.trim();
    const deviceName = (document.getElementById('settings-device-name') as HTMLInputElement).value.trim() || identity?.device_name || '';
    const deviceType = (document.getElementById('settings-device-type') as HTMLSelectElement).value;
    if (!passphrase) {
      await reloadSettingsView({ message: 'Introduce una passphrase para cambiar de identidad.', tone: 'error' });
      return;
    }

    // Auto-save current identity as a profile before switching groups,
    // so the user can switch back without re-entering the passphrase.
    if (identity?.configured && identity.device_name) {
      const existingProfiles = await invoke<ProfilesPayload>('list_identity_profiles').catch(() => ({ profiles: [] as IdentityProfileInfo[] }));
      const alreadySaved = existingProfiles.profiles.some(p => p.active);
      if (!alreadySaved) {
        await invoke('save_current_identity_profile', { args: { name: identity.device_name, make_active: true } }).catch(() => {});
      }
    }

    if (!identity?.configured) {
      await invoke<IdentityInfo>('setup_identity', {
        args: {
          passphrase,
          device_name: deviceName || 'Dispositivo',
          device_type: deviceType,
        },
      });
      await reloadSettingsView({ message: 'Identidad creada correctamente.', tone: 'ok' });
      return;
    }

    const result = await invoke<UpdateIdentityResult>('update_identity', {
      args: {
        passphrase,
        device_name: deviceName,
        device_type: deviceType,
      },
    });

    await reloadSettingsView({
      message: result.requires_restart
        ? 'Identidad cambiada sin borrar caché. Reinicia la app para completar el cambio de grupo.'
        : 'Identidad cambiada.',
      tone: result.requires_restart ? 'warn' : 'ok',
    });
  });

  document.getElementById('btn-save-profile')?.addEventListener('click', async () => {
    const name = (document.getElementById('settings-profile-name') as HTMLInputElement).value.trim();
    if (!name) {
      await reloadSettingsView({ message: 'Escribe un nombre de perfil.', tone: 'error' });
      return;
    }
    await invoke<ProfilesPayload>('save_current_identity_profile', { args: { name, make_active: false } });
    await reloadSettingsView({ message: `Perfil "${name}" guardado.`, tone: 'ok' });
  });

  document.getElementById('btn-activate-profile')?.addEventListener('click', async () => {
    const select = document.getElementById('settings-profile-select') as HTMLSelectElement | null;
    const name = select?.value?.trim();
    if (!name) return;
    await invoke<UpdateIdentityResult>('activate_identity_profile', { args: { name } });
    await reloadSettingsView({
      message: `Perfil "${name}" activado. Reinicia la app para reinicializar discovery con total limpieza.`,
      tone: 'warn',
    });
  });

  document.getElementById('btn-delete-profile')?.addEventListener('click', async () => {
    const select = document.getElementById('settings-profile-select') as HTMLSelectElement | null;
    const name = select?.value?.trim();
    if (!name) return;
    await invoke<ProfilesPayload>('delete_identity_profile', { args: { name } });
    await reloadSettingsView({ message: `Perfil "${name}" eliminado.`, tone: 'ok' });
  });

  document.getElementById('btn-clear-cache')?.addEventListener('click', async () => {
    await invoke('clear_received_cache');
    await reloadSettingsView({ message: 'Caché local limpiada.', tone: 'ok' });
  });

  document.getElementById('btn-delete-identity')?.addEventListener('click', async () => {
    await invoke('delete_identity_only');
    await reloadSettingsView({
      message: 'Identidad eliminada. La caché local se mantiene intacta.',
      tone: 'warn',
    });
  });

  document.getElementById('btn-reset')?.addEventListener('click', async () => {
    const ok = await invoke<boolean>('confirm_reset');
    if (!ok) return;
    await invoke('reset_all_data');
    await reloadSettingsView({
      message: 'Todos los datos locales han sido eliminados.',
      tone: 'warn',
    });
  });
}

async function loadContent() {
  [localContent, peerContent] = await Promise.all([
    invoke<ContentItem[]>('get_local_content'),
    invoke<PeerAnnouncement[]>('get_peers'),
  ]);
  publishedIds = new Set(localContent.filter(i => i.is_published).map(i => i.id));
  onlineDevices = [...new Set(peerContent.map(p => p.device_name))];
}

// ── Tauri events ──────────────────────────────────────────────────────────────

function setupEventListeners() {
  listen('hub-activate', () => {
    if (collapsed) {
      void expand();
      return;
    }
    scheduleHubRelayout();
  });
  if (!windowRelayoutHandlersInstalled) {
    windowRelayoutHandlersInstalled = true;
    window.addEventListener('focus', () => scheduleHubRelayout());
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') {
        scheduleHubRelayout();
      }
    });
    if (IS_TAURI) {
      void getCurrentWindow().onFocusChanged(({ payload }) => {
        if (payload) scheduleHubRelayout();
      });
      void getCurrentWindow().onScaleChanged(() => scheduleHubRelayout());
    }
  }
  listen<PeerContentPayload>('peer-content-available', ({ payload }) => {
    const ann = payload.announcement;
    // On duplicate mDNS resolves the new announcement may have a truncated preview
    // (NSD TXT records have size limits). Preserve whatever is better.
    const existing = peerContent.find(p => p.content_id === ann.content_id);
    if (existing) {
      if (existing._localSrc) ann._localSrc = existing._localSrc; // keep cached asset URL
      if (existing.preview.startsWith('data:image') && !ann.preview.startsWith('data:image'))
        ann.preview = existing.preview; // keep full-res thumbnail
    }
    peerContent = [...peerContent.filter(p => p.content_id !== ann.content_id), ann];
    if (!onlineDevices.includes(ann.device_name)) onlineDevices = [...onlineDevices, ann.device_name];
    updateHeader();
    renderPeerContent();
  });
  listen<{ content_id: string; device_name: string }>('peer-content-gone', ({ payload }) => {
    const removed = peerContent.find(p => p.content_id === payload.content_id);
    const deviceName = payload.device_name || removed?.device_name || '';
    peerContent = peerContent.filter(p => p.content_id !== payload.content_id);
    if (deviceName && !peerContent.some(p => p.device_name === deviceName))
      onlineDevices = onlineDevices.filter(d => d !== deviceName);
    updateHeader();
    renderPeerContent();
  });
  listen<PeerContentPayload>('direct-notify-received', ({ payload }) => {
    const ann = payload.announcement;
    peerContent = [ann, ...peerContent.filter(p => p.content_id !== ann.content_id)];
    updateHeader();
    renderPeerContent();
    if (collapsed) expand();
    switchTab('red');
  });
  listen<string>('peer-online', ({ payload: deviceName }) => {
    presenceDevices.add(deviceName);
    // Do NOT add to onlineDevices — a peer is only "visible" when it has active content.
    // This prevents idle/present-but-empty peers from showing in the counter or send buttons.
    updateHeader();
    renderPeerContent();
  });
  // The core stopped emission by itself (5-minute safety window or LAN change).
  // Without this the card kept saying "Parar" and stayed `live`.
  listen<PublishEndedPayload>('publish-ended', ({ payload }) => {
    const ended = new Set(payload?.content_ids ?? []);
    if (ended.size === 0) {
      publishedIds.clear();
    } else {
      for (const id of ended) publishedIds.delete(id);
    }
    updateHeader();
    renderLocalContent();
    showToast(payload?.reason === 'network'
      ? t('publish.ended_network')
      : t('publish.ended_lifetime'));
  });
  listen<string>('peer-offline', ({ payload: deviceName }) => {
    presenceDevices.delete(deviceName);
    // Remove from onlineDevices only if they also have no active content
    if (!peerContent.some(p => p.device_name === deviceName)) {
      onlineDevices = onlineDevices.filter(d => d !== deviceName);
    }
    updateHeader();
    renderPeerContent();
  });
  listen<FirewallStatus>('firewall-blocked', ({ payload }) => {
    showFirewallModal(payload);
  });
  scheduleHubRelayout();
  startPeerSync();
}

// ── Setup screen ──────────────────────────────────────────────────────────────

function renderSetup() {
  document.getElementById('app')!.innerHTML = `
    <div class="hub-setup">
      <div class="setup-row">
        <div class="setup-logo">${iconHub(24)}</div>
        <h1>FenixHub</h1>
        <p>Portapapeles efímero · sin cuenta · sin nube</p>
      </div>
      <div class="device-type-row">
        ${DEVICE_TYPES.map(dt => `
          <button class="device-type-btn${dt.id === selectedDeviceType ? ' active' : ''}" data-dtype="${dt.id}" title="${dt.label}">
            ${dt.icon()}<span>${dt.label}</span>
          </button>`).join('')}
      </div>
      <div class="setup-fields">
        <input type="text"     id="device-name" placeholder="Nombre de este dispositivo" style="max-width:190px" autocomplete="off" />
        <div class="password-field setup-password-field">
          <input type="password" id="passphrase" placeholder="Nombre del grupo (igual en todos)" autocomplete="off" />
          <button class="password-toggle" id="passphrase-toggle" type="button" aria-label="Mostrar passphrase" aria-pressed="false" title="Mostrar passphrase">
            ${iconEye(15)}
          </button>
        </div>
        <button id="setup-btn">${iconCheckmark(11)} Activar</button>
      </div>
      <p class="setup-error" id="setup-error" aria-live="polite"></p>
    </div>`;

  // Device type picker
  document.querySelectorAll('.device-type-btn').forEach(btn => {
    btn.addEventListener('click', () => {
      selectedDeviceType = (btn as HTMLElement).dataset.dtype!;
      document.querySelectorAll('.device-type-btn').forEach(b =>
        b.classList.toggle('active', (b as HTMLElement).dataset.dtype === selectedDeviceType));
    });
  });
  bindPasswordToggle('passphrase', 'passphrase-toggle');

  const submit = async () => {
    const passphrase = (document.getElementById('passphrase') as HTMLInputElement).value.trim();
    const deviceName = (document.getElementById('device-name') as HTMLInputElement).value.trim();
    if (!passphrase || !deviceName) return;
    const btn = document.getElementById('setup-btn') as HTMLButtonElement;
    const errorNode = document.getElementById('setup-error') as HTMLParagraphElement;
    errorNode.textContent = '';
    btn.disabled = true; btn.textContent = 'Activando…';
    try {
      identity = await invoke<IdentityInfo>('setup_identity', {
        args: { passphrase, device_name: deviceName, device_type: selectedDeviceType },
      });
      await loadContent(); renderHub(); setupEventListeners();
    } catch (error) {
      btn.disabled = false;
      btn.innerHTML = `${iconCheckmark(11)} Activar`;
      errorNode.textContent = error instanceof Error ? error.message : String(error);
    }
  };
  document.getElementById('setup-btn')!.addEventListener('click', submit);
  document.addEventListener('keydown', function h(e) {
    if (e.key === 'Enter') { submit(); document.removeEventListener('keydown', h); }
  });
}

function bindPasswordToggle(inputId: string, buttonId: string) {
  const input = document.getElementById(inputId) as HTMLInputElement | null;
  const button = document.getElementById(buttonId) as HTMLButtonElement | null;
  if (!input || !button) return;

  const setVisible = (visible: boolean) => {
    input.type = visible ? 'text' : 'password';
    button.setAttribute('aria-pressed', String(visible));
    button.setAttribute('aria-label', visible ? 'Ocultar passphrase' : 'Mostrar passphrase');
    button.title = visible ? 'Ocultar passphrase' : 'Mostrar passphrase';
    button.innerHTML = visible ? iconEyeOff(15) : iconEye(15);
  };

  setVisible(false);
  button.addEventListener('click', event => {
    event.preventDefault();
    setVisible(input.type === 'password');
    input.focus();
  });
}

// ── Hub ───────────────────────────────────────────────────────────────────────

function renderHub() {
  document.getElementById('app')!.innerHTML = `
    <div class="hub" id="hub-root">

      <!-- ── Expanded header ─────────────────────────────────────────── -->
      <header class="hub-header hub-expanded-header" id="hub-header" data-tauri-drag-region>
        <div class="hub-logo">${iconHub(18)}</div>
        <span class="hub-title">FenixHub</span>
        <span class="hub-device-label" title="Dispositivo: ${escapeHtml(identity?.device_name ?? '')}">
          ${deviceTypeIcon(identity?.device_type ?? 'desktop', 13)}
        </span>

        <div class="hub-tabs" id="hub-tabs">
          <button class="tab active" data-tab="local">${iconInbox(10)} Local <span class="badge" id="count-local">0</span></button>
          <button class="tab"        data-tab="red"  >${iconWifi(10)}  Red   <span class="badge" id="count-red">0</span></button>
        </div>

        <div class="hub-status">
          <div class="status-dot scanning" id="status-dot"></div>
          <span id="status-text">Buscando…</span>
          <span class="enc-badge" title="Cifrado AES-256-GCM extremo a extremo activo">${iconLock(9)}</span>
        </div>

        <div class="hub-actions">
          <button class="btn-icon" id="btn-paste" title="Pegar portapapeles">${iconClipboard(13)}</button>
          <button class="btn-icon" id="btn-share-folder" title="Compartir carpeta">${iconFolder(13)}</button>
          <button class="btn-icon" id="btn-share-all" title="Compartir todo con todos">${iconBroadcast(13)}</button>
          <button class="btn-icon" id="btn-settings"  title="Ajustes">${iconGear(13)}</button>
          <button class="btn-icon" id="btn-collapse"  title="Minimizar a notch">${iconMinus(13)}</button>
          <button class="btn-icon danger" id="btn-close" title="Ocultar al tray">${iconX(12)}</button>
        </div>
      </header>

      <!-- ── Collapsed pill ──────────────────────────────────────────── -->
      <header class="hub-header hub-pill-header" id="hub-pill-header" data-tauri-drag-region>
        <div class="hub-logo pill-logo">${iconHub(16)}</div>
        <button class="pill-tab" id="pill-tab-local" data-pill-tab="local">${iconInbox(10)} Local <span class="badge" id="count-local-mini">0</span></button>
        <button class="pill-tab pill-tab-red" id="pill-tab-red" data-pill-tab="red">${iconWifi(10)} Red <span class="badge badge-red" id="count-red-mini">0</span></button>
        <button class="btn-icon danger pill-close" id="btn-pill-close" title="Cerrar al tray">${iconX(11)}</button>
      </header>

      <div class="tab-panel active" id="panel-local"></div>
      <div class="tab-panel"        id="panel-red"></div>

      <!-- Copy confirmation: small, under the cards -->
      <p class="copy-notice" id="copy-notice" role="status" aria-live="polite"></p>
    </div>`;

  // Tabs
  document.getElementById('hub-tabs')!.addEventListener('click', (e) => {
    const btn = (e.target as HTMLElement).closest('.tab') as HTMLElement;
    if (btn?.dataset.tab) switchTab(btn.dataset.tab as 'local' | 'red');
  });

  document.getElementById('btn-paste')!.addEventListener('click', () => {
    void pasteClipboardToHub(true);
  });

  // Share folder
  document.getElementById('btn-share-folder')!.addEventListener('click', async () => {
    if (!IS_TAURI) { showToast('Solo disponible en desktop'); return; }
    try {
      const item = await invoke<ContentItem | null>('share_folder');
      if (item) {
        localContent.unshift(item);
        if (activeTab !== 'local') switchTab('local'); else renderLocalContent();
      }
    } catch (e) {
      showToast(`Error: ${e instanceof Error ? e.message : e}`);
    }
  });

  // Share all
  document.getElementById('btn-share-all')!.addEventListener('click', async () => {
    const allPublished = localContent.length > 0 && localContent.every(i => publishedIds.has(i.id));
    if (allPublished) {
      publishedIds.clear();
      renderLocalContent();
      try { await invoke('unpublish_all'); }
      catch (e) { await loadContent(); renderLocalContent(); showToast(`Error: ${e instanceof Error ? e.message : e}`); }
    } else {
      const ids = localContent.filter(i => !publishedIds.has(i.id)).map(i => i.id);
      if (ids.length === 0) return;
      ids.forEach(id => publishedIds.add(id));
      renderLocalContent();
      try { await invoke('publish_all', { contentIds: ids }); }
      catch (e) { ids.forEach(id => publishedIds.delete(id)); renderLocalContent(); showToast(`Error: ${e instanceof Error ? e.message : e}`); }
    }
  });

  // Settings
  document.getElementById('btn-settings')!.addEventListener('click', async () => {
    await invoke('open_settings');
  });

  // Collapse → pill
  document.getElementById('btn-collapse')!.addEventListener('click', () => collapse());

  // Close app (expanded)
  document.getElementById('btn-close')!.addEventListener('click', async () => {
    await closeApp();
  });

  // Pill tab buttons → expand + switch to tab
  document.querySelectorAll<HTMLButtonElement>('.pill-tab').forEach(btn => {
    btn.addEventListener('click', async () => {
      const tab = btn.dataset.pillTab as 'local' | 'red';
      await expand();
      switchTab(tab);
    });
  });

  // Pill close → send to tray
  document.getElementById('btn-pill-close')!.addEventListener('click', async () => {
    await closeApp();
  });

  // Drag-to-hub (HTML5 — browser files and text)
  const hub = document.getElementById('hub-root')!;

  hub.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    showHubContextMenu(e.clientX, e.clientY);
  });
  document.addEventListener('click', hideHubContextMenu);
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') hideHubContextMenu();
  });

  hub.addEventListener('dragover', (e) => { e.preventDefault(); e.dataTransfer!.dropEffect = 'copy'; hub.classList.add('drag-over'); });
  hub.addEventListener('dragleave', (e) => {
    if (!(e.relatedTarget as HTMLElement)?.closest('#hub-root')) hub.classList.remove('drag-over');
  });
  hub.addEventListener('drop', async (e) => {
    e.preventDefault(); hub.classList.remove('drag-over');
    const files = Array.from((e as DragEvent).dataTransfer?.files ?? []);
    if (files.length > 0) {
      const items = await Promise.all(files.map(addBrowserFileToHub));
      localContent = [...items, ...localContent];
      updateHeader();
      if (activeTab !== 'local') switchTab('local'); else renderLocalContent();
      return;
    }
    const text = (e as DragEvent).dataTransfer?.getData('text/plain');
    if (text) {
      const item = await invoke<ContentItem>('add_text_content', { text });
      localContent = [item, ...localContent];
      updateHeader();
      if (activeTab !== 'local') switchTab('local'); else renderLocalContent();
    }
  });

  // Native drag-drop (Tauri onDragDropEvent — filesystem paths via WebView2).
  // Virtual-file sources (Outlook, OneDrive, ZIP viewer) give empty paths because
  // WebView2 exposes CF_HDROP only. Fall back to Ctrl+V for those.
  let lastNativeDropSig = '';
  let lastNativeDropAt = 0;

  function isDuplicateNativeDrop(paths: string[]): boolean {
    const sig = paths.join('\n');
    const now = Date.now();
    if (sig.length > 0 && sig === lastNativeDropSig && (now - lastNativeDropAt) < 250) {
      return true;
    }
    lastNativeDropSig = sig;
    lastNativeDropAt = now;
    return false;
  }

  if (IS_TAURI) {
    (async () => {
      try {
        await getCurrentWindow().onDragDropEvent(async (event) => {
          switch (event.payload.type) {
            case 'enter':
            case 'over':
              hub.classList.add('drag-over');
              break;
            case 'leave':
              hub.classList.remove('drag-over');
              break;
            case 'drop': {
              hub.classList.remove('drag-over');
              const paths = (event.payload.paths ?? []).filter(
                (p): p is string => typeof p === 'string' && p.length > 0,
              );
              if (paths.length > 0) {
                if (!isDuplicateNativeDrop(paths)) {
                  await commitDroppedItems(paths.map(p => addFileByPathToHub(p)));
                }
              } else {
                // Outlook attachments, unsynced OneDrive files, ZIP entries, etc.:
                // WebView2 has no path for them. Suggest Ctrl+V.
                showDragFallbackHint();
              }
              break;
            }
          }
        });
      } catch {
        // HTML5 drop handler above covers the remaining cases.
      }

      try {
        await listen('fenix://drag-enter', () => hub.classList.add('drag-over'));
        await listen('fenix://drag-leave', () => hub.classList.remove('drag-over'));
      } catch { /* ignore */ }

      try {
        await listen<NativeDragReceivedPayload>('fenix://drag-received', async ({ payload }) => {
          hub.classList.remove('drag-over');
          const paths = (payload?.paths ?? []).filter(
            (p): p is string => typeof p === 'string' && p.length > 0,
          );
          if (paths.length > 0) {
            // If both WebView2 and native IDropTarget paths arrive, keep one insert.
            if (!isDuplicateNativeDrop(paths)) {
              await commitDroppedItems(paths.map(p => addFileByPathToHub(p)));
            }
          } else {
            showDragFallbackHint();
          }
        });
      } catch {
        // onDragDropEvent remains available if custom native listener can't attach.
      }
    })();
  }

  async function addFileByPathToHub(path: string): Promise<ContentItem> {
    return invoke<ContentItem>('add_file_by_path', { path });
  }

  function prependLocalItems(items: ContentItem[]) {
    if (items.length === 0) return;
    const ids = new Set(items.map(i => i.id));
    localContent = [...items, ...localContent.filter(i => !ids.has(i.id))];
    updateHeader();
    if (activeTab !== 'local') switchTab('local'); else renderLocalContent();
  }

  async function commitDroppedItems(tasks: Array<Promise<ContentItem>>) {
    if (tasks.length === 0) return;
    const settled = await Promise.allSettled(tasks);
    const items = settled
      .filter((r): r is PromiseFulfilledResult<ContentItem> => r.status === 'fulfilled')
      .map(r => r.value);
    if (items.length > 0) {
      prependLocalItems(items);
    }
    const firstError = settled.find((r): r is PromiseRejectedResult => r.status === 'rejected');
    if (firstError) {
      const msg = firstError.reason instanceof Error ? firstError.reason.message : String(firstError.reason);
      showToast(msg);
    }
  }

  let hubContextMenu: HTMLElement | null = null;

  function showHubContextMenu(x: number, y: number) {
    hideHubContextMenu();
    const menu = document.createElement('div');
    menu.className = 'hub-context-menu';
    menu.innerHTML = `<button type="button" data-action="paste">${iconClipboard(12)} Pegar portapapeles</button>`;
    menu.querySelector<HTMLButtonElement>('[data-action="paste"]')!.addEventListener('click', (event) => {
      event.stopPropagation();
      hideHubContextMenu();
      void pasteClipboardToHub(true);
    });
    document.body.appendChild(menu);
    const rect = menu.getBoundingClientRect();
    menu.style.left = `${Math.min(x, window.innerWidth - rect.width - 6)}px`;
    menu.style.top = `${Math.min(y, window.innerHeight - rect.height - 6)}px`;
    hubContextMenu = menu;
  }

  function hideHubContextMenu() {
    hubContextMenu?.remove();
    hubContextMenu = null;
  }

  async function pasteClipboardToHub(showEmptyToast = false) {
    try {
      const items = await invoke<ContentItem[]>('paste_clipboard_content');
      if (items.length > 0) {
        prependLocalItems(items);
        return;
      }
      if (showEmptyToast) {
        showToast('Portapapeles vacío o no compatible');
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast(msg || 'No se pudo pegar');
    }
  }

  function isEditableTarget(target: EventTarget | null) {
    if (!(target instanceof HTMLElement)) return false;
    const tag = target.tagName.toLowerCase();
    return target.isContentEditable || tag === 'input' || tag === 'textarea';
  }

  let nativePasteToken = 0;
  document.addEventListener('keydown', (e) => {
    if (!IS_TAURI || !(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 'v') return;
    if (isEditableTarget(e.target)) return;
    const token = Date.now();
    nativePasteToken = token;
    window.setTimeout(() => {
      if (nativePasteToken !== token) return;
      void pasteClipboardToHub(false);
    }, 90);
  });

  // Ctrl+V → add to hub
  document.addEventListener('paste', async (e) => {
    nativePasteToken = 0;
    const cd = e.clipboardData;
    if (!cd) return;

    // Files from file explorer (Ctrl+C on one or more files)
    if (cd.files.length > 0) {
      await commitDroppedItems(Array.from(cd.files).map(addBrowserFileToHub));
      return;
    }

    // Image from clipboard (screenshot, copied image)
    const imgItem = Array.from(cd.items).find(i => i.kind === 'file' && i.type.startsWith('image/'));
    if (imgItem) {
      const blob = imgItem.getAsFile();
      if (!blob) return;
      const file = new File([blob], `clipboard-${Date.now()}.png`, { type: blob.type || 'image/png' });
      const ci = await addBrowserFileToHub(file);
      prependLocalItems([ci]);
      return;
    }

    // Plain text
    const text = cd.getData('text/plain').trim();
    if (text) {
      const ci = await invoke<ContentItem>('add_text_content', { text });
      prependLocalItems([ci]);
    }
  });

  updateHeader();
  renderLocalContent();
  renderPeerContent();
}

async function collapse() {
  collapsed = true;
  document.getElementById('hub-root')!.classList.add('collapsed');
  document.getElementById('btn-collapse')!.innerHTML = iconChevronDown(13);
  document.getElementById('btn-collapse')!.title = 'Mostrar FenixHub';
  windowModeTransitioning = true;
  try {
    await setWindowSize(W_PILL, H_PILL);
  } finally {
    windowModeTransitioning = false;
  }
  scheduleHubRelayout();
}

async function expand() {
  collapsed = false;
  windowModeTransitioning = true;
  try {
    await setWindowSize(W, H);
  } finally {
    windowModeTransitioning = false;
  }
  document.getElementById('hub-root')!.classList.remove('collapsed');
  document.getElementById('btn-collapse')!.innerHTML = iconMinus(13);
  document.getElementById('btn-collapse')!.title = 'Minimizar a notch';
  switchTab(activeTab);
  scheduleHubRelayout();
}

function renderTab(tab: 'local' | 'red') {
  if (tab === 'local') {
    renderLocalContent();
  } else {
    renderPeerContent();
  }
}

function switchTab(tab: 'local' | 'red') {
  activeTab = tab;
  document.querySelectorAll('.tab').forEach(t =>
    t.classList.toggle('active', (t as HTMLElement).dataset.tab === tab));
  document.querySelectorAll('.tab-panel').forEach(p =>
    p.classList.toggle('active', p.id === `panel-${tab}`));
  renderTab(tab);
}

function updateHeader() {
  const lc = document.getElementById('count-local');
  const rc = document.getElementById('count-red');
  const lcMini = document.getElementById('count-local-mini');
  const rcMini = document.getElementById('count-red-mini');
  if (lc) lc.textContent = String(localContent.length);
  if (rc) rc.textContent = String(peerContent.length);
  if (lcMini) lcMini.textContent = String(localContent.length);
  if (rcMini) rcMini.textContent = String(peerContent.length);

  const dot = document.getElementById('status-dot');
  const txt = document.getElementById('status-text');
  if (!dot || !txt) return;
  if (onlineDevices.length > 0) {
    dot.className = 'status-dot online';
    txt.textContent = `${onlineDevices.length} disp.`;
  } else {
    dot.className = 'status-dot scanning';
    txt.textContent = 'Buscando…';
  }
}

// ── Drag-to-scroll ────────────────────────────────────────────────────────────

function attachDragScroll(el: HTMLElement) {
  let isDown = false;
  let startX = 0;
  let scrollLeft = 0;

  el.addEventListener('mousedown', (e) => {
    if ((e.target as HTMLElement).closest('button, a, input, .content-card')) return;
    isDown = true;
    el.style.cursor = 'grabbing';
    startX = e.pageX - el.offsetLeft;
    scrollLeft = el.scrollLeft;
    // NOTE: do NOT call e.preventDefault() here — it cancels dragstart on child cards
    el.style.userSelect = 'none';
  });

  el.addEventListener('mouseleave', () => { isDown = false; el.style.cursor = ''; el.style.userSelect = ''; });
  el.addEventListener('mouseup',    () => { isDown = false; el.style.cursor = ''; el.style.userSelect = ''; });

  el.addEventListener('mousemove', (e) => {
    if (!isDown) return;
    const x    = e.pageX - el.offsetLeft;
    const walk = (x - startX) * 1.4;
    el.scrollLeft = scrollLeft - walk;
  });
}

// ── Local panel ───────────────────────────────────────────────────────────────

function renderLocalContent() {
  const container = document.getElementById('panel-local')!;
  const canUseDirectMode = directModeSupported();
  updateHeader();
  const validIds = new Set(localContent.map(item => item.id));
  for (const id of dragPayloadCache.keys()) {
    if (!validIds.has(id)) {
      dragPayloadCache.delete(id);
    }
  }

  if (localContent.length === 0) {
    container.innerHTML = `
      <div class="empty-state">
        ${iconInboxLarge()}
        <p>Arrastra contenido aquí o cópialo al portapapeles para añadirlo al hub</p>
      </div>`;
    return;
  }

  container.innerHTML = `<div class="card-grid">${localContent.map(item => {
    const pub = publishedIds.has(item.id);
    // One click copies: a dedicated button so it is obvious, instead of relying
    // on clicking the preview text.
    const copyBtn = `<button class="btn-copy" data-id="${item.id}" data-action="copy" title="${escapeAttr(t('copy.title'))}">${iconCopy(9)} ${t('copy.button')}</button>`;
    const actionBtns = pub
      ? `${copyBtn}${canUseDirectMode
          ? `<button class="btn-direct-mode" data-id="${item.id}" data-action="direct-mode" title="Modo directo AirDrop">${iconWifi(9)} Directo</button>`
          : ''}
          <button class="btn-stop" data-id="${item.id}" data-action="stop">■ Parar</button>`
      : [
          copyBtn,
          `<button class="btn-broadcast" data-id="${item.id}" data-action="broadcast">${iconBroadcast(9)} Todos</button>`,
          ...onlineDevices.map(d =>
            `<button class="btn-direct" data-id="${item.id}" data-action="direct" data-device="${escapeHtml(d)}">${iconDevice(9)} ${escapeHtml(d)}</button>`
          )
        ].join('');

    const visualKind = contentVisualKind(item);
    const thumbSrc = imageThumbSrc(item.preview);
    const isImg = item.content_type === 'image' && !!thumbSrc;
    const topContent = isImg
      ? `<img class="card-thumb" src="${escapeAttr(thumbSrc)}" draggable="false" />
         <div class="card-image-caption">${escapeHtml(item.file_name || 'imagen recibida')}</div>`
      : `<div class="card-top">
           <div class="type-icon ${visualKind}">${typeIcon(item)}</div>
           <div class="card-body">
             <div class="card-preview">${escapeHtml(cardPreviewLabel(item))}</div>
           </div>
         </div>`;

    const liveTag = pub ? ' · <span style="color:var(--accent)">live</span>' : '';
    // For image cards: merge size + actions into one compact row (no separate meta row)
    const metaRow = isImg ? '' : `<div class="card-meta">${humanSize(item.size_bytes)}${liveTag}</div>`;
    const actionsRow = isImg
      ? `<div class="card-actions card-actions-img">
           <span class="card-size-inline">${humanSize(item.size_bytes)}${liveTag}</span>
           ${actionBtns}
         </div>`
      : `<div class="card-actions">${actionBtns}</div>`;

    return `
    <div class="card-wrap">
      <div class="content-card${pub ? ' broadcasting' : ''}${isImg ? ' image-card' : ''}" data-id="${item.id}" draggable="${item.content_type === 'text' || !IS_WINDOWS ? 'true' : 'false'}">
        ${topContent}
        ${metaRow}
        ${actionsRow}
      </div>
      <button class="btn-delete" data-id="${item.id}" title="Quitar del hub">${iconX(8)}</button>
    </div>`;
  }).join('')}</div>`;

  container.querySelectorAll('[data-action]').forEach(btn => {
    btn.addEventListener('click', async (e) => {
      e.stopPropagation();
      const el = btn as HTMLElement;
      const id = el.dataset.id!;
      const action = el.dataset.action!;
      if (action === 'direct-mode') {
        if (!directModeSupported()) { showToast('Modo Directo no disponible en este equipo.'); return; }
        openDirectModeModal(id);
        return;
      }
      if (action === 'copy') {
        const item = localContent.find(i => i.id === id);
        if (item) await copyLocalItem(item);
        return;
      }
      // Optimistic: update UI immediately, then invoke backend
      if (action === 'stop') publishedIds.delete(id);
      else if (action === 'broadcast' || action === 'direct') publishedIds.add(id);
      renderLocalContent();
      try {
        if (action === 'stop') {
          await invoke('unpublish_content', { id });
        } else if (action === 'broadcast') {
          await invoke('publish_content', { args: { content_id: id, target_device: null } });
        } else if (action === 'direct') {
          await invoke('publish_content', { args: { content_id: id, target_device: el.dataset.device! } });
        }
      } catch (err) {
        // Roll back optimistic update on failure
        if (action === 'stop') publishedIds.add(id); else publishedIds.delete(id);
        renderLocalContent();
        showToast(`Error: ${err instanceof Error ? err.message : err}`);
      }
    });
  });

  container.querySelectorAll('.btn-delete').forEach(btn => {
    btn.addEventListener('click', async () => {
      const id = (btn as HTMLElement).dataset.id!;
      await invoke('remove_content', { id });
      publishedIds.delete(id);
      localContent = localContent.filter(i => i.id !== id);
      updateHeader(); renderLocalContent();
    });
  });

  // Click on card body/thumb/caption → copy to clipboard, or extract for folders
  container.querySelectorAll('.card-body, .card-thumb, .card-image-caption').forEach(el => {
    (el as HTMLElement).style.cursor = 'pointer';
    el.addEventListener('click', async () => {
      const card = (el as HTMLElement).closest('.content-card') as HTMLElement;
      if (card?.dataset.suppressClick === '1') {
        delete card.dataset.suppressClick;
        return;
      }
      const item = localContent.find(i => i.id === card?.dataset.id);
      if (!item) return;
      await copyLocalItem(item);
      if (card) {
        card.style.outline = '1px solid var(--accent)';
        setTimeout(() => card.style.outline = '', 600);
      }
    });
  });

  container.querySelectorAll('.content-card').forEach(card => {
    const cardEl = card as HTMLElement;
    const id = cardEl.dataset.id;
    const item = localContent.find(entry => entry.id === id);
    if (id) {
      cardEl.addEventListener('pointerdown', () => {
        void warmupDragPayload(id);
      }, { passive: true });
      cardEl.addEventListener('mouseenter', () => {
        void warmupDragPayload(id);
      });
    }

    // Windows: WebView2 cannot turn asset:// URLs into CF_HDROP, so the drag is
    // started natively (OLE). Linux: WebKitGTK's own drag source is used, which
    // delivers text/uri-list to the target application.
    if (IS_TAURI && IS_WINDOWS && id && item && item.content_type !== 'text') {
      let dragStartPoint: { x: number; y: number } | null = null;
      let nativeDragStarted = false;

      cardEl.addEventListener('pointerdown', (event) => {
        if (event.button !== 0 || (event.target as HTMLElement).closest('button')) return;
        dragStartPoint = { x: event.clientX, y: event.clientY };
        nativeDragStarted = false;
        // Capture pointer so the browser can't start an HTML drag ghost
        cardEl.setPointerCapture(event.pointerId);
      }, { passive: true });

      cardEl.addEventListener('pointermove', (event) => {
        if (!dragStartPoint || nativeDragStarted) return;
        if ((event.buttons & 1) === 0) {
          dragStartPoint = null;
          return;
        }

        const dx = event.clientX - dragStartPoint.x;
        const dy = event.clientY - dragStartPoint.y;
        if ((dx * dx) + (dy * dy) < 36) return;

        nativeDragStarted = true;
        dragStartPoint = null;
        cardEl.dataset.suppressClick = '1';
        setTimeout(() => {
          if (cardEl.dataset.suppressClick === '1') delete cardEl.dataset.suppressClick;
        }, 800);

        // Release capture so Windows receives mouse messages for DoDragDrop
        try { cardEl.releasePointerCapture(event.pointerId); } catch (_) {}
        event.preventDefault();

        invoke('start_native_file_drag', { id }).catch((err) => {
          showToast(t('drag.failed', { error: String(err) }));
        });
      });

      const clearNativeDragStart = () => {
        dragStartPoint = null;
        nativeDragStarted = false;
      };
      cardEl.addEventListener('pointerup', clearNativeDragStart, { passive: true });
      cardEl.addEventListener('pointercancel', clearNativeDragStart, { passive: true });
    }

    // dragstart: hand real content to the target application.
    //
    // * text  → text/plain with the full text (not the truncated preview)
    // * image / file / folder → text/uri-list pointing at the cached temp file
    //   plus its path as text/plain, so editors, terminals and chat apps get
    //   something usable instead of a generic arrow with no payload.
    cardEl.addEventListener('dragstart', (event) => {
      if ((event.target as HTMLElement).closest('button')) { event.preventDefault(); return; }
      if (!id || !item) { event.preventDefault(); return; }

      const dataTransfer = (event as DragEvent).dataTransfer;
      if (!dataTransfer) return;
      dataTransfer.effectAllowed = 'copy';

      if (item.content_type === 'text') {
        dataTransfer.setData('text/plain', item.data_text || item.preview);
        return;
      }

      if (IS_WINDOWS) {
        // Native OLE drag owns the transfer on Windows.
        event.preventDefault();
        return;
      }

      const payload = dragPayloadCache.get(id);
      if (payload?.uri_list) {
        dataTransfer.setData('text/uri-list', payload.uri_list);
      }
      const text = payload?.text ?? item.file_name ?? item.preview;
      dataTransfer.setData('text/plain', text);

      // Payload warm-up is best effort; if it is not there yet, ask for it now
      // (the drag already carries the text fallback, so nothing is lost).
      if (!payload && IS_TAURI) void warmupDragPayload(id);
    });
  });

  attachDragScroll(document.getElementById('panel-local')!);
}

/// Copies a local card to the system clipboard and says what was copied.
/// One click: the button, the preview or the thumbnail all end up here.
async function copyLocalItem(item: ContentItem): Promise<void> {
  try {
    if (item.content_type === 'folder') {
      if (!IS_TAURI) throw new Error('desktop only');
      await invoke('extract_folder', { id: item.id });
      showCopyNotice(t('copy.folder_hint'));
      return;
    }
    if (IS_TAURI) {
      await invoke('write_local_to_clipboard', { id: item.id });
    } else {
      await navigator.clipboard.writeText(item.preview);
    }
    showCopyNotice(copyNoticeFor(item));
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    if (message.includes('incomplete-transfer')) {
      showToast(t('copy.incomplete'));
    } else {
      showToast(t('copy.failed', { error: message }));
    }
  }
}

function copyNoticeFor(item: ContentItem): string {
  switch (item.content_type) {
    case 'text':
      return t('copy.text');
    case 'image':
      return t('copy.image');
    case 'folder':
      return t('copy.folder');
    default:
      return t('copy.file');
  }
}

let copyNoticeTimer = 0;

/// Small confirmation under the cards ("Texto copiado al portapapeles").
function showCopyNotice(message: string): void {
  const slot = document.getElementById('copy-notice');
  if (!slot) {
    showToast(message);
    return;
  }
  slot.textContent = message;
  slot.classList.add('visible');
  window.clearTimeout(copyNoticeTimer);
  copyNoticeTimer = window.setTimeout(() => {
    slot.classList.remove('visible');
  }, 3600);
}

// ── Direct Mode Modal ─────────────────────────────────────────────────────────

interface DirectPeer {
  device_id: string;
  device_name: string;
  ephemeral_group_id: string;
  rssi: number;
  selected: boolean;
}

let directModalContentId: string | null = null;
let directModalPeerRefresh: ReturnType<typeof setInterval> | null = null;

async function openDirectModeModal(contentId: string) {
  if (!directModeSupported()) {
    showToast('Modo Directo no disponible en este equipo.');
    return;
  }
  directModalContentId = contentId;

  // Start sender mode discovery
  await invoke('start_direct_mode_sender');

  // Show modal
  const overlay = createModalOverlay();
  document.body.appendChild(overlay);

  const modal = document.createElement('div');
  modal.className = 'direct-modal';
  modal.innerHTML = `
    <div class="direct-modal-header">
      <span>${iconWifi(18)} Modo Directo</span>
      <button class="modal-close" id="direct-modal-close">${iconX(14)}</button>
    </div>
    <div class="direct-modal-body">
      <p class="direct-hint">Buscando dispositivos cercanos...</p>
      <div class="direct-peers-list" id="direct-peers-list">
        <div class="direct-empty">Iniciando...</div>
      </div>
    </div>
    <div class="direct-modal-footer">
      <button class="btn-cancel" id="direct-cancel">Cancelar</button>
      <button class="btn-accept" id="direct-accept" disabled>Enviar a 0</button>
    </div>`;

  overlay.querySelector('.modal-backdrop')!.appendChild(modal);

  document.getElementById('direct-modal-close')!.addEventListener('click', closeDirectModal);
  document.getElementById('direct-cancel')!.addEventListener('click', closeDirectModal);
  document.getElementById('direct-accept')!.addEventListener('click', () => {
    void acceptDirectModal();
  });

  // Start refreshing peers list
  directModalPeerRefresh = setInterval(() => {
    void refreshDirectPeers();
  }, 1500);
  void refreshDirectPeers();
}

async function refreshDirectPeers() {
  try {
    const resp = await invoke<{ peers: DirectPeer[] }>('get_direct_peers');

    const list = document.getElementById('direct-peers-list');
    if (!list) return;

    if (resp.peers.length === 0) {
      list.innerHTML = `<div class="direct-empty">No hay dispositivos cerca.<br> Asegúrate de que el otro dispositivo también tenga FenixHub abierto en modo directo.</div>`;
      return;
    }

    list.innerHTML = resp.peers.map(peer => {
      const rssiBars = signalBars(peer.rssi);
      return `
        <div class="direct-peer-item" data-peer-id="${escapeHtml(peer.device_id)}">
          <div class="direct-peer-info">
            <div class="direct-peer-name">${escapeHtml(peer.device_name)}</div>
            <div class="direct-peer-id">Grupo: ${escapeHtml(peer.ephemeral_group_id)}</div>
          </div>
          <div class="direct-peer-signal">${rssiBars}</div>
          <div class="direct-peer-check">
            <button class="peer-select-btn" data-peer-id="${escapeHtml(peer.device_id)}">
              ${peer.selected ? iconCheckmark(16) : iconCircle(16)}
            </button>
          </div>
        </div>`;
    }).join('');

    list.querySelectorAll('.peer-select-btn').forEach(btn => {
      (btn as HTMLElement).addEventListener('click', () => {
        const peerId = (btn as HTMLElement).dataset.peerId!;
        toggleDirectPeer(peerId);
        void refreshDirectPeers();
      });
    });

    const selectedCount = resp.peers.filter(p => p.selected).length;
    const acceptBtn = document.getElementById('direct-accept') as HTMLButtonElement;
    acceptBtn.textContent = `Enviar a ${selectedCount}`;
    acceptBtn.disabled = selectedCount === 0;

    // Update header
    const hint = document.querySelector('.direct-hint');
    if (hint) {
      hint.textContent = resp.peers.length > 0
        ? `${resp.peers.length} dispositivo(s) encontrado(s)`
        : 'Buscando dispositivos...';
    }
  } catch (e) {
    console.error('Failed to refresh direct peers', e);
  }
}

let selectedDirectPeerIds: Set<string> = new Set();

async function toggleDirectPeer(peerId: string) {
  if (selectedDirectPeerIds.has(peerId)) {
    selectedDirectPeerIds.delete(peerId);
  } else {
    selectedDirectPeerIds.add(peerId);
  }
  await invoke('toggle_direct_peer', { peer_id: peerId });
}

async function acceptDirectModal() {
  if (selectedDirectPeerIds.size === 0 || !directModalContentId) return;

  const selected = Array.from(selectedDirectPeerIds);
  await invoke('accept_direct_peers', {
    args: {
      selected_peer_ids: selected,
      content_id: directModalContentId,
    },
  });

  showToast(`Enviando a ${selected.length} dispositivo(s)...`);
  closeDirectModal();
}

function closeDirectModal() {
  if (directModalPeerRefresh) {
    clearInterval(directModalPeerRefresh);
    directModalPeerRefresh = null;
  }
  selectedDirectPeerIds.clear();
  invoke('cancel_direct_mode').catch(() => {});

  const overlay = document.querySelector('.modal-overlay');
  if (overlay) overlay.remove();

  renderLocalContent();
}

function createModalOverlay(): HTMLElement {
  const overlay = document.createElement('div');
  overlay.className = 'modal-overlay';
  overlay.innerHTML = `<div class="modal-backdrop"></div>`;
  overlay.querySelector('.modal-backdrop')!.addEventListener('click', (e) => {
    if (e.target === overlay.querySelector('.modal-backdrop')) closeDirectModal();
  });
  return overlay;
}

// ── Firewall modal (Desktop) ───────────────────────────────────────────────

function showFirewallModal(status: FirewallStatus) {
  // Only show once per session
  if (document.getElementById('firewall-modal')) return;

  const isWindowsFirewall = status.firewall_type === 'windows_defender';
  const manualCmd = isWindowsFirewall
    ? `netsh advfirewall firewall add rule name="FenixHub TCP ${status.port}" dir=in action=allow protocol=TCP localport=${status.port}`
    : status.firewall_type === 'ufw'
      ? `sudo ufw allow ${status.port}/tcp`
      : `sudo iptables -I INPUT -p tcp --dport ${status.port} -j ACCEPT`;
  const autoPromptHint = isWindowsFirewall
    ? 'pedirá confirmación de administrador (UAC)'
    : 'pedirá contraseña de root';
  const terminalHint = isWindowsFirewall
    ? 'PowerShell o CMD como administrador'
    : 'una terminal';

  const overlay = document.createElement('div');
  overlay.className = 'modal-overlay';
  overlay.id = 'firewall-modal-overlay';
  overlay.innerHTML = `<div class="modal-backdrop"></div>`;

  const modal = document.createElement('div');
  modal.className = 'direct-modal';
  modal.id = 'firewall-modal';
  modal.innerHTML = `
    <div class="direct-modal-header">
      <span>⚠ Firewall bloqueando conexiones</span>
      <button class="modal-close" id="fw-modal-close">${iconX(14)}</button>
    </div>
    <div class="direct-modal-body">
      <p style="margin:0 0 8px">El firewall (<b>${status.firewall_type}</b>) puede bloquear que otros dispositivos se conecten al puerto <b>${status.port}/tcp</b>.</p>
      <p style="margin:0 0 8px">Pulsa <b>Añadir regla</b> para añadirla automáticamente (${autoPromptHint}), o copia el comando y ejecútalo en ${terminalHint}:</p>
      <code class="fw-cmd" id="fw-cmd-text" style="display:block;background:rgba(255,255,255,0.07);padding:8px;border-radius:6px;font-size:12px;word-break:break-all;cursor:pointer" title="Copiar">${manualCmd}</code>
      <p id="fw-result-msg" style="margin:8px 0 0;font-size:12px;min-height:16px"></p>
    </div>
    <div class="direct-modal-footer">
      <button class="btn-cancel" id="fw-dismiss">Ignorar</button>
      <button class="btn-cancel" id="fw-copy-cmd">Copiar comando</button>
      <button class="btn-accept" id="fw-add-rule">Añadir regla</button>
    </div>`;

  overlay.querySelector('.modal-backdrop')!.appendChild(modal);
  document.body.appendChild(overlay);

  const closeModal = () => overlay.remove();

  document.getElementById('fw-modal-close')!.addEventListener('click', closeModal);
  document.getElementById('fw-dismiss')!.addEventListener('click', closeModal);

  document.getElementById('fw-cmd-text')!.addEventListener('click', () => {
    void navigator.clipboard.writeText(manualCmd).then(() => {
      const msg = document.getElementById('fw-result-msg')!;
      msg.textContent = 'Comando copiado al portapapeles.';
    });
  });

  document.getElementById('fw-copy-cmd')!.addEventListener('click', () => {
    void navigator.clipboard.writeText(manualCmd).then(() => {
      const msg = document.getElementById('fw-result-msg')!;
      msg.textContent = 'Comando copiado al portapapeles.';
    });
  });

  document.getElementById('fw-add-rule')!.addEventListener('click', () => {
    const btn = document.getElementById('fw-add-rule') as HTMLButtonElement;
    const msg = document.getElementById('fw-result-msg')!;
    btn.disabled = true;
    btn.textContent = 'Aplicando...';
    invoke<boolean>('request_firewall_allow', { port: status.port })
      .then((added) => {
        if (added) {
          msg.style.color = '#69ff47';
          msg.textContent = 'Regla añadida correctamente. Los dispositivos ya pueden conectarse.';
          btn.textContent = 'Listo';
          setTimeout(closeModal, 2500);
        } else {
          msg.style.color = '#ffa040';
          msg.textContent = 'Cancelado. Puedes añadir la regla manualmente con el comando de arriba.';
          btn.disabled = false;
          btn.textContent = 'Añadir regla';
        }
      })
      .catch((err: unknown) => {
        msg.style.color = '#ff5555';
        msg.textContent = String(err);
        btn.disabled = false;
        btn.textContent = 'Añadir regla';
      });
  });
}

function signalBars(rssi: number): string {
  if (rssi >= -60) return '●●●';
  if (rssi >= -75) return '●●○';
  if (rssi >= -90) return '●○○';
  return '○○○';
}

// ── Red panel ─────────────────────────────────────────────────────────────────

function renderPeerContent() {
  const container = document.getElementById('panel-red')!;
  updateHeader();

  if (peerContent.length === 0) {
    container.innerHTML = `
      <div class="empty-state">
        ${iconWifiLarge()}
        <p>Sin contenido de otros dispositivos en la red</p>
      </div>`;
    return;
  }

  container.innerHTML = `<div class="card-grid">${peerContent.map(item => {
    // _localSrc: full-res asset:// URL set after local cache; preview: mDNS base64 thumbnail
    const thumbSrc = item.content_type === 'image'
      ? imageThumbSrc(item._localSrc || item.preview)
      : null;
    const visualKind = contentVisualKind(item);
    const topContent = thumbSrc
      ? `<img class="card-thumb" src="${escapeAttr(thumbSrc)}" />`
      : `<div class="card-top">
           <div class="type-icon ${visualKind}">${typeIcon(item)}</div>
           <div class="card-body">
             <div class="card-preview">${escapeHtml(cardPreviewLabel(item))}</div>
           </div>
         </div>`;
    return `
    <div class="content-card peer-card">
      ${topContent}
      <div class="card-meta card-device">
        ${iconDevice(9)} ${escapeHtml(item.device_name)} · ${humanSize(item.size_bytes)}
      </div>
      <div class="card-actions">
        <button class="btn-peer-secondary" data-peer-action="copy" data-id="${item.content_id}">${iconCopy(9)} Copiar</button>
        <button class="btn-peer-secondary" data-peer-action="save" data-id="${item.content_id}">${iconSave(9)} Guardar</button>
      </div>
    </div>`;
  }).join('')}</div>`;

  container.querySelectorAll<HTMLButtonElement>('[data-peer-action]').forEach(btn => {
    btn.addEventListener('click', async () => {
      const id = btn.dataset.id!;
      const action = btn.dataset.peerAction!;
      const previousMarkup = btn.innerHTML;
      btn.disabled = true;

      try {
        if (action === 'copy') {
          btn.textContent = 'Copiando…';
          const result = await invoke<{ cached_path: string | null }>('copy_peer_content', peerCommandArgs(id));
          if (result?.cached_path) {
            // Persist asset URL in peerContent so re-renders keep the thumbnail
            const assetSrc = convertFileSrc(result.cached_path);
            peerContent = peerContent.map(p =>
              p.content_id === id ? { ...p, _localSrc: assetSrc } : p
            );
            renderPeerContent();
          }
          flashPeerAction(btn, 'Copiado');
          return;
        }

        btn.textContent = 'Guardando…';
        const result = await invoke<SaveContentResult>('save_peer_content_as', peerCommandArgs(id));
        if (result.saved) {
          flashPeerAction(btn, 'Guardado');
        } else {
          btn.disabled = false;
          btn.innerHTML = previousMarkup;
        }
      } catch (e) {
        console.error(`peer action ${action} failed:`, e);
        const msg = e instanceof Error ? e.message : String(e);
        // If the peer is unreachable, remove stale content from the UI.
        // The backend also cleans up peer_store, but the frontend event
        // may not have arrived yet (mDNS cross-platform race).
        if (msg.includes('incomplete-transfer')) {
          btn.disabled = false;
          btn.innerHTML = previousMarkup;
          showToast(t('copy.incomplete'));
          return;
        }
        if (isPeerUnreachableError(msg)) {
          peerContent = peerContent.filter(p => p.content_id !== id);
          updateHeader();
          renderPeerContent();
          showToast('Contenido no disponible — peer desconectado');
          return;
        }
        btn.disabled = false;
        btn.textContent = 'Error';
        window.setTimeout(() => {
          if (!btn.isConnected) return;
          btn.innerHTML = previousMarkup;
          btn.disabled = false;
        }, 1400);
      }
    });
  });

  attachDragScroll(document.getElementById('panel-red')!);
}

function flashPeerAction(button: HTMLButtonElement, label: string) {
  button.textContent = label;
  window.setTimeout(() => {
    if (!button.isConnected) return;
    renderPeerContent();
  }, 900);
}

/// Returns true if the error message indicates the peer is no longer reachable.
/// Used to proactively remove stale content from the "red" tab when copy/save
/// fails because the sender closed their hub or left the network.
function isPeerUnreachableError(msg: string): boolean {
  const lower = msg.toLowerCase();
  return (
    lower.includes('peer content not found') ||
    lower.includes('peer content') && lower.includes('not found') ||
    lower.includes('connection refused') ||
    lower.includes('connection reset') ||
    lower.includes('network is unreachable') ||
    lower.includes('host unreachable') ||
    lower.includes('no route to host') ||
    lower.includes('eof') ||
    lower.includes('broken pipe') ||
    lower.includes('http error') && lower.includes('404') ||
    lower.includes('http error') && lower.includes('502') ||
    lower.includes('http error') && lower.includes('503')
  );
}

// ── Periodic peer sync ───────────────────────────────────────────────────────
// mDNS ServiceRemoved events don't always fire across platforms (Linux↔Windows).
// This interval syncs the frontend peerContent with the backend peer_store
// every 4 seconds, removing stale entries that the event system missed.
let peerSyncInterval: ReturnType<typeof setInterval> | null = null;

function startPeerSync() {
  if (peerSyncInterval !== null) return;
  peerSyncInterval = setInterval(async () => {
    if (!IS_TAURI || document.visibilityState !== 'visible') return;
    try {
      const freshPeers = await invoke<PeerAnnouncement[]>('get_peers');
      const freshIds = new Set(freshPeers.map(p => p.content_id));
      const currentIds = new Set(peerContent.map(p => p.content_id));
      // Remove peers that are in the frontend but no longer in the backend
      let changed = false;
      for (const id of currentIds) {
        if (!freshIds.has(id)) {
          peerContent = peerContent.filter(p => p.content_id !== id);
          changed = true;
        }
      }
      if (changed) {
        updateHeader();
        renderPeerContent();
      }
    } catch { /* ignore sync errors */ }
  }, 4000);
}

// ── Icons ─────────────────────────────────────────────────────────────────────

const svg = (s: number, vb: string, path: string, extra = 'stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"') =>
  `<svg width="${s}" height="${s}" viewBox="${vb}" fill="none" ${extra}>${path}</svg>`;

const LOGO_SRC = './logo-mark.png';

function iconHub(s: number) {
  return `<img src="${LOGO_SRC}" alt="FenixHub" width="${s}" height="${s}" style="display:block;object-fit:contain;" />`;
}
function deviceTypeIcon(type: string, s: number) {
  switch (type) {
    case 'desktop':
      return svg(s,'0 0 20 18','<rect x="1" y="1" width="18" height="13" rx="2" stroke-width="1.5"/><line x1="6" y1="17" x2="14" y2="17" stroke-width="1.5"/><line x1="10" y1="14" x2="10" y2="17" stroke-width="1.5"/>');
    case 'laptop':
      return svg(s,'0 0 20 18','<rect x="2" y="2" width="16" height="11" rx="1.5" stroke-width="1.5"/><path d="M0,16 Q10,14 20,16" stroke-width="1.5" fill="none"/>');
    case 'phone':
      return svg(s,'0 0 14 20','<rect x="1" y="1" width="12" height="18" rx="3" stroke-width="1.5"/><line x1="5.5" y1="16.5" x2="8.5" y2="16.5" stroke-width="1.5"/>');
    case 'tablet':
      return svg(s,'0 0 16 20','<rect x="1" y="1" width="14" height="18" rx="2.5" stroke-width="1.5"/><line x1="6" y1="16.5" x2="10" y2="16.5" stroke-width="1.5"/>');
    case 'server':
      return svg(s,'0 0 20 18','<rect x="1" y="1" width="18" height="7" rx="1.5" stroke-width="1.5"/><rect x="1" y="10" width="18" height="7" rx="1.5" stroke-width="1.5"/><circle cx="4.5" cy="4.5" r="1" fill="currentColor" stroke="none"/><circle cx="4.5" cy="13.5" r="1" fill="currentColor" stroke="none"/>');
    default:
      return iconDevice(s);
  }
}
function iconCheckmark(s: number) {
  return svg(s,'0 0 16 16','<polyline points="2.5,8 6.5,12 13.5,4" stroke-width="2.2"/>');
}
function iconCircle(s: number) {
  return svg(s,'0 0 16 16','<circle cx="8" cy="8" r="5.5" stroke-width="1.8"/>');
}
function iconInbox(s: number) {
  return svg(s,'0 0 16 16','<rect x="1.5" y="1.5" width="13" height="13" rx="2" stroke-width="1.7"/><polyline points="1.5,10 4.5,10 5.5,12.5 10.5,12.5 11.5,10 14.5,10" stroke-width="1.7"/>');
}
function iconWifi(s: number) {
  return svg(s,'0 0 16 16','<path d="M1.5,6 Q8,1 14.5,6" stroke-width="1.7"/><path d="M3.5,9 Q8,5.5 12.5,9" stroke-width="1.7"/><path d="M5.5,12 Q8,10 10.5,12" stroke-width="1.7"/><circle cx="8" cy="14" r="0.8" fill="currentColor" stroke="none"/>');
}
function iconBroadcast(s: number) {
  return svg(s,'0 0 16 16','<circle cx="8" cy="8" r="2" stroke-width="1.8"/><path d="M4,4 Q8,0.5 12,4" stroke-width="1.8"/><path d="M2.5,2.5 Q8,-1.5 13.5,2.5" stroke-width="1.8"/><path d="M4,12 Q8,15.5 12,12" stroke-width="1.8"/><path d="M2.5,13.5 Q8,17.5 13.5,13.5" stroke-width="1.8"/>');
}
function iconX(s: number) {
  return svg(s,'0 0 14 14','<line x1="2" y1="2" x2="12" y2="12" stroke-width="2"/><line x1="12" y1="2" x2="2" y2="12" stroke-width="2"/>');
}
function iconCopy(s: number) {
  return svg(s,'0 0 16 16','<rect x="5" y="3" width="8" height="10" rx="1.6" stroke-width="1.6"/><path d="M3.5,11.5 H3 a1.5,1.5 0 0 1 -1.5,-1.5 V4.5 A1.5,1.5 0 0 1 3,3 h5" stroke-width="1.6"/>');
}
function iconClipboard(s: number) {
  return svg(s,'0 0 16 16','<path d="M6 2.5h4l.8 1.5H13a1.5 1.5 0 0 1 1.5 1.5V13A1.5 1.5 0 0 1 13 14.5H3A1.5 1.5 0 0 1 1.5 13V5.5A1.5 1.5 0 0 1 3 4h2.2L6 2.5Z" stroke-width="1.5"/><path d="M5.5 4.5h5" stroke-width="1.5"/><path d="M5 8h6M5 11h4" stroke-width="1.5"/>');
}
function iconSave(s: number) {
  return svg(s,'0 0 16 16','<path d="M3,2.5 H11.5 L13.5,4.5 V13.5 H2.5 V3 A0.5,0.5 0 0 1 3,2.5 Z" stroke-width="1.6"/><rect x="5" y="9" width="6" height="3.5" rx="0.8" stroke-width="1.4"/><path d="M5,2.8 V6.3 H10.5 V2.8" stroke-width="1.4"/>');
}
function iconDevice(s: number) {
  return svg(s,'0 0 14 14','<rect x="1" y="2" width="12" height="9" rx="1.5" stroke-width="1.6"/><line x1="4" y1="13" x2="10" y2="13" stroke-width="1.6"/>');
}
function iconMinus(s: number) {
  return svg(s,'0 0 14 14','<line x1="2" y1="7" x2="12" y2="7" stroke-width="2"/>');
}
function iconGear(s: number) {
  return svg(s,'0 0 16 16','<circle cx="8" cy="8" r="2.5" stroke-width="1.5" fill="none"/><path d="M8 1v2M8 13v2M1 8h2M13 8h2M3.1 3.1l1.4 1.4M11.5 11.5l1.4 1.4M3.1 12.9l1.4-1.4M11.5 4.5l1.4-1.4" stroke-width="1.5"/>');
}
function iconChevronDown(s: number) {
  return svg(s,'0 0 14 14','<polyline points="2,4.5 7,9.5 12,4.5" stroke-width="2"/>');
}
function iconLock(s: number) {
  return svg(s,'0 0 14 14','<rect x="2" y="6" width="10" height="7" rx="1.5" stroke-width="1.6"/><path d="M4,6 V4 a4,4 0 0 1 6,0 V6" stroke-width="1.6" fill="none"/>');
}
function iconEye(s: number) {
  return svg(s,'0 0 18 18','<path d="M1.8,9s2.7-4.5 7.2-4.5S16.2,9 16.2,9 13.5,13.5 9,13.5 1.8,9 1.8,9Z" stroke-width="1.6"/><circle cx="9" cy="9" r="2.2" stroke-width="1.6"/>');
}
function iconEyeOff(s: number) {
  return svg(s,'0 0 18 18','<path d="M2.2,2.2 15.8,15.8" stroke-width="1.7"/><path d="M6.5,4.9A7.4,7.4 0 0 1 9,4.5C13.5,4.5 16.2,9 16.2,9a13.2,13.2 0 0 1-2.5,2.8" stroke-width="1.6"/><path d="M11.1,13.1A7.2,7.2 0 0 1 9,13.5C4.5,13.5 1.8,9 1.8,9a13.2,13.2 0 0 1 2.4-2.7" stroke-width="1.6"/><path d="M7.4,7.4a2.2,2.2 0 0 0 3.2,3.2" stroke-width="1.6"/>');
}
function iconInboxLarge() {
  return svg(36,'0 0 24 24','<rect x="2" y="2" width="20" height="20" rx="3" stroke-width="1.2"/><polyline points="2,15 7,15 8.5,19 15.5,19 17,15 22,15" stroke-width="1.2"/>');
}
function iconWifiLarge() {
  return svg(36,'0 0 24 24','<path d="M1.5,9 Q12,1 22.5,9" stroke-width="1.2"/><path d="M4.5,13 Q12,7.5 19.5,13" stroke-width="1.2"/><path d="M7.5,17 Q12,13.5 16.5,17" stroke-width="1.2"/><circle cx="12" cy="20.5" r="1.2" fill="currentColor" stroke="none"/>');
}
function typeIcon(item: { content_type: string; preview: string; file_name?: string | null; mime_type?: string | null }) {
  switch (contentVisualKind(item)) {
    case 'text':
      return svg(14,'0 0 16 16','<line x1="3" y1="5" x2="13" y2="5" stroke-width="1.8"/><line x1="3" y1="8" x2="13" y2="8" stroke-width="1.8"/><line x1="3" y1="11" x2="9" y2="11" stroke-width="1.8"/>');
    case 'image':
      return svg(14,'0 0 16 16','<rect x="2" y="3" width="12" height="10" rx="1.5" stroke-width="1.8"/><circle cx="6" cy="6.5" r="1" stroke-width="1.8"/><polyline points="2,11 5.5,8 7.5,10 10,7.5 14,11" stroke-width="1.8"/>');
    case 'folder':
      return svg(14,'0 0 16 16','<path d="M1.5,4.5 h5 l1.5,2 h6 a1,1 0 0 1 1,1 v5 a1,1 0 0 1 -1,1 h-12 a1,1 0 0 1 -1,-1 v-7 a1,1 0 0 1 1,-1 z" stroke-width="1.8"/>');
    case 'audio':
      return svg(14,'0 0 16 16','<path d="M4,6 H2.8 a1,1 0 0 0 -1,1 v2 a1,1 0 0 0 1,1 H4 l4,3 V3 Z" stroke-width="1.6"/><path d="M10.5,5.5 Q12.2,8 10.5,10.5" stroke-width="1.6"/><path d="M12.5,3.5 Q15,8 12.5,12.5" stroke-width="1.4"/>');
    case 'video':
      return svg(14,'0 0 16 16','<rect x="2" y="3.5" width="9" height="9" rx="1.5" stroke-width="1.6"/><path d="M11,6.5 14,4.8 v6.4 L11,9.5 Z" stroke-width="1.6"/>');
    case 'pdf':
      return svg(14,'0 0 16 16','<path d="M10,2 H4 a1.5,1.5 0 0 0 -1.5,1.5 v9 a1.5,1.5 0 0 0 1.5,1.5 h8 a1.5,1.5 0 0 0 1.5,-1.5 V5.5 Z" stroke-width="1.5"/><polyline points="10,2 10,5.5 13.5,5.5" stroke-width="1.5"/><text x="4.1" y="11.6" font-size="4.4" font-weight="700" fill="currentColor" stroke="none">PDF</text>');
    case 'archive':
      return svg(14,'0 0 16 16','<path d="M3,2.5 h7 l3,3 v8 H3 Z" stroke-width="1.5"/><path d="M9.8,2.7 v3 h3" stroke-width="1.5"/><path d="M6.4,3.2 v1.2M7.6,4.4 v1.2M6.4,5.6 v1.2M7.6,6.8 v1.2M6.4,8 h2.2 v2.6 H6.4 Z" stroke-width="1.1"/>');
    case 'code':
      return svg(14,'0 0 16 16','<path d="M6,4 2.5,8 6,12" stroke-width="1.8"/><path d="M10,4 13.5,8 10,12" stroke-width="1.8"/><path d="M8.8,3.2 7.2,12.8" stroke-width="1.6"/>');
    case 'spreadsheet':
      return svg(14,'0 0 16 16','<path d="M3,2.5 h10 v11 H3 Z" stroke-width="1.5"/><path d="M3,6 h10M3,9.5 h10M6.5,2.5 v11M10,2.5 v11" stroke-width="1.2"/>');
    case 'document':
      return svg(14,'0 0 16 16','<path d="M10,2 H4 a1.5,1.5 0 0 0 -1.5,1.5 v9 a1.5,1.5 0 0 0 1.5,1.5 h8 a1.5,1.5 0 0 0 1.5,-1.5 V5.5 Z" stroke-width="1.5"/><polyline points="10,2 10,5.5 13.5,5.5" stroke-width="1.5"/><path d="M5,8 h6M5,10.5 h5" stroke-width="1.3"/>');
    default:
      return svg(14,'0 0 16 16','<path d="M10,2 H4 a1.5,1.5 0 0 0 -1.5,1.5 v9 a1.5,1.5 0 0 0 1.5,1.5 h8 a1.5,1.5 0 0 0 1.5,-1.5 V5.5 Z" stroke-width="1.8"/><polyline points="10,2 10,5.5 13.5,5.5" stroke-width="1.8"/>');
  }
}

function iconFolder(s: number) { return svg(s,'0 0 16 16','<path d="M1.5,4.5 h5 l1.5,2 h6 a1,1 0 0 1 1,1 v5 a1,1 0 0 1 -1,1 h-12 a1,1 0 0 1 -1,-1 v-7 a1,1 0 0 1 1,-1 z" stroke-width="1.8"/>'); }

async function warmupDragPayload(id: string): Promise<void> {
  if (!IS_TAURI || dragPayloadCache.has(id)) return;
  try {
    const payload = await invoke<DragPayload>('prepare_local_drag', { id });
    dragPayloadCache.set(id, payload);
  } catch {
    // Drag has a sync fallback path; cache warm-up is best-effort.
  }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

function escapeHtml(s: string) { return s.replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;'); }
function escapeAttr(s: string) { return escapeHtml(s).replace(/"/g, '&quot;').replace(/'/g, '&#39;'); }
type ContentVisualKind =
  | 'text'
  | 'image'
  | 'folder'
  | 'audio'
  | 'video'
  | 'pdf'
  | 'archive'
  | 'code'
  | 'spreadsheet'
  | 'document'
  | 'file';

function contentVisualKind(item: { content_type: string; preview: string; file_name?: string | null; mime_type?: string | null }): ContentVisualKind {
  if (item.content_type === 'text') return 'text';
  if (item.content_type === 'image') return 'image';
  if (item.content_type === 'folder') return 'folder';

  const mime = (item.mime_type || '').toLowerCase();
  const name = (item.file_name || item.preview || '').toLowerCase();
  const ext = name.split(/[?#]/, 1)[0].split('.').pop() || '';

  if (mime.startsWith('audio/') || ['wav', 'wave', 'mp3', 'm4a', 'aac', 'flac', 'ogg', 'oga', 'opus', 'wma', 'aif', 'aiff', 'mid', 'midi'].includes(ext)) return 'audio';
  if (mime.startsWith('video/') || ['mp4', 'mov', 'mkv', 'webm', 'avi', 'wmv', 'm4v', 'mpeg', 'mpg'].includes(ext)) return 'video';
  if (mime === 'application/pdf' || ext === 'pdf') return 'pdf';
  if (['zip', 'rar', '7z', 'tar', 'gz', 'tgz', 'bz2', 'xz'].includes(ext)) return 'archive';
  if (['js', 'ts', 'tsx', 'jsx', 'rs', 'py', 'go', 'java', 'kt', 'swift', 'c', 'cpp', 'h', 'hpp', 'cs', 'sh', 'zsh', 'json', 'toml', 'yaml', 'yml', 'md', 'html', 'css', 'sql'].includes(ext)) return 'code';
  if (mime.includes('spreadsheet') || mime.includes('excel') || ['xls', 'xlsx', 'csv', 'ods'].includes(ext)) return 'spreadsheet';
  if (mime.includes('word') || mime.includes('document') || ['doc', 'docx', 'odt', 'rtf'].includes(ext)) return 'document';

  return 'file';
}

function cardPreviewLabel(item: { content_type: string; preview: string; file_name?: string | null }) {
  if (item.file_name) return item.file_name;
  if (item.content_type === 'image' && item.preview.startsWith('data:image')) {
    return 'Imagen lista para descargar';
  }
  return item.preview;
}
function imageThumbSrc(src?: string | null) {
  if (!src) return null;
  if (!src.startsWith('data:image')) {
    return /^(asset|blob|file|https?):\/\//i.test(src) ? src : null;
  }
  return isCompleteImageDataUrl(src) ? src : null;
}
function isCompleteImageDataUrl(src: string) {
  const match = /^data:(image\/[a-z0-9.+-]+);base64,([a-z0-9+/=\s]+)$/i.exec(src);
  if (!match) return false;
  const mime = match[1].toLowerCase();
  const payload = match[2].replace(/\s+/g, '');
  try {
    const raw = atob(payload);
    const bytes = Uint8Array.from(raw, ch => ch.charCodeAt(0));
    if (bytes.length < 12) return false;
    if (mime === 'image/jpeg' || mime === 'image/jpg') {
      return bytes[0] === 0xff && bytes[1] === 0xd8
        && bytes[bytes.length - 2] === 0xff && bytes[bytes.length - 1] === 0xd9;
    }
    if (mime === 'image/png') {
      return startsWithBytes(bytes, [0x89, 0x50, 0x4e, 0x47])
        && endsWithBytes(bytes, [0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82]);
    }
    if (mime === 'image/webp') {
      return startsWithBytes(bytes, [0x52, 0x49, 0x46, 0x46])
        && bytes[8] === 0x57 && bytes[9] === 0x45 && bytes[10] === 0x42 && bytes[11] === 0x50;
    }
    if (mime === 'image/gif') {
      return (startsWithBytes(bytes, [0x47, 0x49, 0x46, 0x38, 0x37, 0x61])
        || startsWithBytes(bytes, [0x47, 0x49, 0x46, 0x38, 0x39, 0x61]))
        && bytes[bytes.length - 1] === 0x3b;
    }
    return false;
  } catch {
    return false;
  }
}
function startsWithBytes(bytes: Uint8Array, prefix: number[]) {
  return prefix.every((value, index) => bytes[index] === value);
}
function endsWithBytes(bytes: Uint8Array, suffix: number[]) {
  if (bytes.length < suffix.length) return false;
  const offset = bytes.length - suffix.length;
  return suffix.every((value, index) => bytes[offset + index] === value);
}
function humanSize(b: number) {
  if (b < 1024) return `${b} B`;
  if (b < 1048576) return `${(b/1024).toFixed(1)} KB`;
  return `${(b/1048576).toFixed(1)} MB`;
}
function showToast(message: string) {
  const toast = document.createElement('div');
  toast.className = 'overlay-toast';
  toast.textContent = message;
  document.body.appendChild(toast);
  setTimeout(() => {
    toast.style.opacity = '0';
    setTimeout(() => toast.remove(), 240);
  }, 1800);
}

const WARN_SIZE_BYTES = 100 * 1024 * 1024;   // 100 MB — mostrar aviso
const MAX_SIZE_BYTES  = 500 * 1024 * 1024;   // 500 MB — límite práctico (cifrado en RAM)

async function addBrowserFileToHub(file: File): Promise<ContentItem> {
  if (file.size > MAX_SIZE_BYTES) {
    throw new Error(`El archivo "${file.name}" supera el límite de 500 MB para transferencia cifrada en RAM.`);
  }
  if (file.size > WARN_SIZE_BYTES) {
    showSizeWarning(file.name, file.size);
  }

  // Tauri exposes the real filesystem path on File objects from drag & drop.
  // Use it to let Rust read the bytes directly — no base64, no RAM double.
  const nativePath = IS_TAURI ? (file as unknown as { path?: string }).path : undefined;
  if (nativePath) {
    return invoke<ContentItem>('add_file_by_path', { path: nativePath });
  }

  // Fallback: clipboard images and browser-only mode use base64
  const bytesBase64 = await fileToBase64(file);
  const preview = file.type.startsWith('image/') ? await imageFileToPreview(file) : undefined;
  return invoke<ContentItem>('add_binary_content', {
    args: {
      file_name: file.name || `clipboard-${Date.now()}`,
      mime_type: file.type || null,
      bytes_base64: bytesBase64,
      preview: preview || null,
    },
  });
}

function showDragFallbackHint() {
  const existing = document.getElementById('drag-hint');
  if (existing) return;
  const el = document.createElement('div');
  el.id = 'drag-hint';
  el.className = 'size-warn';
  el.innerHTML = `Ya en portapapeles — usa <kbd>Ctrl+V</kbd> para pegar &nbsp;<button onclick="this.parentElement.remove()">×</button>`;
  document.getElementById('panel-local')?.prepend(el);
  setTimeout(() => el.remove(), 4000);
}

function showSizeWarning(name: string, size: number) {
  const existing = document.getElementById('size-warn');
  if (existing) existing.remove();
  const el = document.createElement('div');
  el.id = 'size-warn';
  el.className = 'size-warn';
  el.innerHTML = `⚠ <strong>${escapeHtml(name)}</strong> (${humanSize(size)}) — archivo grande, puede tardar. <button onclick="this.parentElement.remove()">×</button>`;
  document.getElementById('panel-local')?.prepend(el);
  setTimeout(() => el.remove(), 8000);
}

async function fileToBase64(file: File): Promise<string> {
  const buffer = await file.arrayBuffer();
  let binary = '';
  const chunk = 0x8000;
  const bytes = new Uint8Array(buffer);
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk));
  }
  return btoa(binary);
}

async function imageFileToPreview(file: File): Promise<string | undefined> {
  const bitmap = await createImageBitmap(file).catch(() => null);
  if (!bitmap) return undefined;
  const canvas = document.createElement('canvas');
  canvas.width = 72;
  canvas.height = 72;
  const ctx = canvas.getContext('2d');
  if (!ctx) return undefined;

  const scale = Math.max(canvas.width / bitmap.width, canvas.height / bitmap.height);
  const width = bitmap.width * scale;
  const height = bitmap.height * scale;
  ctx.drawImage(bitmap, (canvas.width - width) / 2, (canvas.height - height) / 2, width, height);
  return canvas.toDataURL('image/jpeg', 0.58);
}

// ── Boot ──────────────────────────────────────────────────────────────────────

if (IS_ANDROID) {
  import('./android').then(m => m.initAndroid());
} else {
  init();
}

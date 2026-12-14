import { invoke } from '@tauri-apps/api/core';
import '@fontsource-variable/manrope/index.css';
import '@fontsource-variable/jetbrains-mono/index.css';
import './styles.css';
import './workspace.css';
import landscape from './range.svg?raw';
import { initAppearance, renderAppearance } from './appearance';
import { icon, navigation, starters } from './navigation';
import { APPROVAL_REFRESH_THROTTLE_MS, CHAT_DRAFT_STORAGE_KEY, CHAT_FAILED_OUTBOX_LIMIT, CHAT_FAILED_OUTBOX_STORAGE_KEY, CHAT_RENDER_MESSAGE_LIMIT, CHAT_SCROLL_STICKY_THRESHOLD_PX, DESKTOP_ERROR_VISIBLE_CHARS, DESKTOP_ERROR_WORK_CHARS, EXPLORER_INITIAL_VISIBLE_ENTRIES, EXPLORER_VISIBLE_INCREMENT, GLOBAL_LAYOUT_STORAGE_KEY, LAYOUT_SCHEMA_VERSION, SETTINGS_SCHEMA_VERSION, WORK_RENDER_EVENT_LIMIT } from './config';
import { cssEscape, escapeHtml } from './html';
import { renderMessage } from './markdown';
import { panelDefinition, panels } from './panels';
import type { ApprovalFeedback, BridgeEvent, BridgeMethodDraft, BridgeRequest, BridgeStatus, BridgeStopResult, CanvasInteraction, CanvasLayoutState, CanvasLayoutTab, CanvasModuleInstance, CanvasScrollSnapshot, ChatScrollSnapshot, FileExplorerEntry, FileExplorerListing, FileExplorerState, Message, PanelId, StartBridgeRequest } from './types';

type FailedChatDraft = {
  id: string;
  content: string;
  kind: 'chat' | 'command';
  error: string;
  createdAt: number;
};

const appElement = document.querySelector<HTMLDivElement>('#app');
if (!appElement) throw new Error('missing #app root');
const app = appElement;

let loadedLayoutStorageKey = '';
let canvasInteraction: CanvasInteraction | null = null;
let forceChatScrollToBottom = false;
let chatResize: ResizeObserver | undefined;
let approvalRefreshInFlight = false;
let lastApprovalRefreshAt = 0;
let renderScheduled = false;
let canvasMode = localStorage.getItem('vegvisir.desktop.view') === 'canvas';
let hideRail = false;
let streamingRenderScheduled = false;
let lastStatusRefreshAt = 0;
let canvasInteractionFrame = 0;
let canvasInteractionDirty = false;

const BRIDGE_STATUS_REFRESH_MS = 2_500;
const STREAMING_RENDER_THROTTLE_MS = 120;
const SLOW_RENDER_WARN_MS = 80;

function defaultLayoutState(): CanvasLayoutState {
  return {
    schemaVersion: LAYOUT_SCHEMA_VERSION,
    activeTabId: 'operations',
    editMode: false,
    gridSize: 24,
    snapToGrid: true,
    tabs: [
      createLayoutTabFromPanels('operations', 'Operations', ['explorer', 'chat', 'work', 'approvals']),
      createLayoutTabFromPanels('provider-control', 'Provider Control', ['providers', 'commands', 'capabilities', 'settings']),
      createLayoutTabFromPanels('review', 'Review', ['diff', 'evidence', 'work', 'sessions']),
      createLayoutTabFromPanels('memory-skills', 'Memory and Skills', ['memory', 'skills', 'system', 'chat']),
      createLayoutTabFromPanels('integrations', 'Integrations', ['integrations', 'tools', 'openai', 'capabilities']),
    ],
  };
}

function createLayoutTabFromPanels(id: string, name: string, panelIds: PanelId[]): CanvasLayoutTab {
  const positions = [
    { x: 32, y: 32 },
    { x: 824, y: 32 },
    { x: 32, y: 688 },
    { x: 584, y: 688 },
  ];
  return {
    id,
    name,
    modules: panelIds.map((panelId, index) => {
      const panel = panelDefinition(panelId);
      const position = positions[index] ?? { x: 32 + index * 48, y: 32 + index * 48 };
      return {
        id: `${id}-${panelId}-${index}`,
        panelId,
        title: panel.label,
        x: position.x,
        y: position.y,
        width: panel.defaultWidth,
        height: panel.defaultHeight,
        collapsed: false,
        locked: false,
        z: index + 1,
      };
    }),
  };
}

function workspaceLayoutStorageKey(): string {
  const workspace = String(state?.session?.workspace ?? state?.settings?.workspace ?? '').trim();
  if (!workspace) return GLOBAL_LAYOUT_STORAGE_KEY;
  const safe = workspace.replace(/[^a-z0-9._-]+/gi, '_').replace(/^_+|_+$/g, '').slice(0, 120);
  return safe ? `vegvisir.desktop.layouts.${safe}` : GLOBAL_LAYOUT_STORAGE_KEY;
}

function loadLayouts(): CanvasLayoutState {
  const key = workspaceLayoutStorageKey();
  loadedLayoutStorageKey = key;
  const raw = localStorage.getItem(key) ?? localStorage.getItem(GLOBAL_LAYOUT_STORAGE_KEY);
  if (!raw) return defaultLayoutState();
  try {
    return normalizeLayoutState(JSON.parse(raw));
  } catch {
    return defaultLayoutState();
  }
}

function normalizeLayoutState(value: Partial<CanvasLayoutState>): CanvasLayoutState {
  const defaults = defaultLayoutState();
  const tabs = Array.isArray(value.tabs)
    ? value.tabs.map(normalizeLayoutTab).filter((tab) => tab.modules.length || tab.name.trim())
    : defaults.tabs;
  const activeTabId = typeof value.activeTabId === 'string' && tabs.some((tab) => tab.id === value.activeTabId)
    ? value.activeTabId
    : (tabs[0]?.id ?? defaults.activeTabId);
  return {
    schemaVersion: LAYOUT_SCHEMA_VERSION,
    activeTabId,
    tabs: tabs.length ? tabs : defaults.tabs,
    editMode: Boolean(value.editMode),
    gridSize: typeof value.gridSize === 'number' && Number.isFinite(value.gridSize) && value.gridSize >= 4 ? value.gridSize : defaults.gridSize,
    snapToGrid: typeof value.snapToGrid === 'boolean' ? value.snapToGrid : defaults.snapToGrid,
  };
}

function normalizeLayoutTab(tab: Partial<CanvasLayoutTab>): CanvasLayoutTab {
  const id = typeof tab.id === 'string' && tab.id.trim() ? tab.id : uniqueId('layout');
  const modules = Array.isArray(tab.modules) ? tab.modules.map(normalizeModuleInstance).filter(Boolean) as CanvasModuleInstance[] : [];
  return {
    id,
    name: typeof tab.name === 'string' && tab.name.trim() ? tab.name : 'Layout',
    modules,
  };
}

function normalizeModuleInstance(module: Partial<CanvasModuleInstance>): CanvasModuleInstance | null {
  if (!isPanelId(module.panelId)) return null;
  const panel = panelDefinition(module.panelId);
  return {
    id: typeof module.id === 'string' && module.id.trim() ? module.id : uniqueId(`module-${module.panelId}`),
    panelId: module.panelId,
    title: typeof module.title === 'string' && module.title.trim() ? module.title : panel.label,
    x: finiteNumber(module.x, 32),
    y: finiteNumber(module.y, 32),
    width: Math.max(panel.minWidth, finiteNumber(module.width, panel.defaultWidth)),
    height: Math.max(panel.minHeight, finiteNumber(module.height, panel.defaultHeight)),
    collapsed: Boolean(module.collapsed),
    locked: Boolean(module.locked),
    z: finiteNumber(module.z, 1),
  };
}

function isPanelId(value: unknown): value is PanelId {
  return typeof value === 'string' && panels.some((panel) => panel.id === value);
}

function finiteNumber(value: unknown, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

function uniqueId(prefix: string): string {
  return `${prefix}-${Date.now()}-${Math.floor(Math.random() * 10000)}`;
}

function saveLayouts(): void {
  const key = workspaceLayoutStorageKey();
  loadedLayoutStorageKey = key;
  localStorage.setItem(key, JSON.stringify(state.layout));
  if (key === GLOBAL_LAYOUT_STORAGE_KEY) localStorage.setItem(GLOBAL_LAYOUT_STORAGE_KEY, JSON.stringify(state.layout));
}

function refreshLayoutStorageScope(): void {
  const key = workspaceLayoutStorageKey();
  if (loadedLayoutStorageKey && key === loadedLayoutStorageKey) return;
  state.layout = loadLayouts();
  canvasInteraction = null;
}

function currentLayout(): CanvasLayoutTab {
  let layout = state.layout.tabs.find((tab) => tab.id === state.layout.activeTabId);
  if (!layout) {
    layout = state.layout.tabs[0] ?? createLayoutTabFromPanels('operations', 'Operations', ['explorer', 'chat', 'work', 'approvals']);
    state.layout.tabs = [layout];
    state.layout.activeTabId = layout.id;
  }
  return layout;
}

function maxModuleZ(layout = currentLayout()): number {
  return layout.modules.reduce((max, module) => Math.max(max, module.z), 0);
}

function snap(value: number): number {
  const gridSize = state.layout.gridSize || 24;
  return state.layout.snapToGrid ? Math.round(value / gridSize) * gridSize : Math.round(value);
}

const state = {
  requestCounter: 0,
  bridgeRunning: false,
  bridgePid: null as number | null,
  bridgeStopping: false,
  autoStartAttempted: false,
  lastStopResult: null as BridgeStopResult | null,
  session: null as any,
  events: [] as BridgeEvent[],
  messages: [] as Message[],
  sessions: [] as any[],
  sessionListWorkspace: '',
  pendingAssistant: '',
  approvals: [] as any[],
  approvalPaused: false,
  approvalFeedback: null as ApprovalFeedback | null,
  approvalActions: {} as Record<string, ApprovalFeedback>,
  tools: [] as any[],
  providers: [] as any[],
  models: [] as any[],
  agents: [] as any[],
  commands: [] as any[],
  capabilities: null as any,
  methodOutputs: {} as Record<string, any>,
  selectedBridgeMethod: '',
  bridgeDraft: emptyBridgeMethodDraft(),
  runtimeStatus: null as any,
  hbseOnboarding: null as any,
  openaiCompat: null as any,
  fileExplorer: defaultFileExplorerState() as FileExplorerState,
  diff: '',
  memory: '',
  systemPrompt: '',
  activePanel: 'chat' as PanelId,
  layout: defaultLayoutState() as CanvasLayoutState,
  busy: false,
  error: '',
  errorDetails: '',
  chatDraft: loadChatDraft(),
  failedOutbox: loadFailedOutbox() as FailedChatDraft[],
  settings: loadSettings(),
};

state.layout = loadLayouts();

function emptyBridgeMethodDraft(): BridgeMethodDraft {
  return {
    raw: '',
    query: '',
    id: '',
    name: '',
    path: '',
    value: '',
    target: '',
    scope: '',
    limit: '',
    global: false,
  };
}

function loadSettings(): StartBridgeRequest {
  const raw = localStorage.getItem('vegvisir.desktop.settings');
  const defaults: StartBridgeRequest = defaultSettings();
  if (!raw) return defaults;
  try {
    const saved = JSON.parse(raw) as StartBridgeRequest;
    const settings = { ...defaults, ...saved };
    // Do not preserve dangerous bypass from older desktop settings. It is a startup-only
    // unsafe mode and must be explicitly re-enabled after this schema migration.
    if (saved.settingsSchemaVersion !== SETTINGS_SCHEMA_VERSION) {
      settings.dangerousBypass = false;
      settings.settingsSchemaVersion = SETTINGS_SCHEMA_VERSION;
      migrateStaleDesktopProviderSettings(settings);
      localStorage.setItem('vegvisir.desktop.settings', JSON.stringify(settings));
    }
    return settings;
  } catch {
    return defaults;
  }
}

function migrateStaleDesktopProviderSettings(settings: StartBridgeRequest): void {
  const provider = String(settings.provider ?? '').trim();
  if (provider === 'openai') settings.provider = 'openai-sso';
}

function defaultSettings(): StartBridgeRequest {
  return {
    vegvisirBinary: '',
    workspace: '',
    provider: '',
    model: '',
    agent: '',
    dangerousBypass: false,
    autoStart: true,
    settingsSchemaVersion: SETTINGS_SCHEMA_VERSION,
  };
}

function defaultFileExplorerState(): FileExplorerState {
  return {
    path: '',
    parent: '',
    home: '',
    entries: [],
    loading: false,
    error: '',
    selectedPath: '',
    visibleLimit: EXPLORER_INITIAL_VISIBLE_ENTRIES,
    truncated: false,
    totalEntries: 0,
    requestToken: 0,
  };
}

function saveSettings(): void {
  state.settings.settingsSchemaVersion = SETTINGS_SCHEMA_VERSION;
  localStorage.setItem('vegvisir.desktop.settings', JSON.stringify(state.settings));
}

function loadChatDraft(): string {
  try {
    return localStorage.getItem(CHAT_DRAFT_STORAGE_KEY) ?? '';
  } catch {
    return '';
  }
}

function saveChatDraft(value: string): void {
  state.chatDraft = value;
  try {
    if (value) localStorage.setItem(CHAT_DRAFT_STORAGE_KEY, value);
    else localStorage.removeItem(CHAT_DRAFT_STORAGE_KEY);
  } catch {
    // Draft recovery is best-effort; never block chat input on storage failures.
  }
}

function loadFailedOutbox(): FailedChatDraft[] {
  try {
    const raw = localStorage.getItem(CHAT_FAILED_OUTBOX_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .map((item) => ({
        id: String(item?.id ?? uniqueId('failed-turn')),
        content: String(item?.content ?? ''),
        kind: (item?.kind === 'command' ? 'command' : 'chat') as FailedChatDraft['kind'],
        error: String(item?.error ?? ''),
        createdAt: Number(item?.createdAt ?? Date.now()),
      }))
      .filter((item) => item.content.trim())
      .slice(0, CHAT_FAILED_OUTBOX_LIMIT);
  } catch {
    return [];
  }
}

function saveFailedOutbox(): void {
  try {
    localStorage.setItem(CHAT_FAILED_OUTBOX_STORAGE_KEY, JSON.stringify(state.failedOutbox.slice(0, CHAT_FAILED_OUTBOX_LIMIT)));
  } catch {
    // Failed-turn recovery is best-effort.
  }
}

function rememberFailedTurn(content: string, kind: 'chat' | 'command', error: unknown): void {
  const trimmed = content.trim();
  if (!trimmed) return;
  state.failedOutbox = [
    {
      id: uniqueId('failed-turn'),
      content: trimmed,
      kind,
      error: compactErrorText(error, DESKTOP_ERROR_VISIBLE_CHARS),
      createdAt: Date.now(),
    },
    ...state.failedOutbox.filter((item) => item.content !== trimmed),
  ].slice(0, CHAT_FAILED_OUTBOX_LIMIT);
  saveFailedOutbox();
}

function restoreFailedTurn(id: string): void {
  const item = state.failedOutbox.find((entry) => entry.id === id);
  if (!item) return;
  saveChatDraft(item.content);
  state.failedOutbox = state.failedOutbox.filter((entry) => entry.id !== id);
  saveFailedOutbox();
  state.activePanel = 'chat';
  render();
  requestAnimationFrame(() => {
    const input = document.querySelector<HTMLTextAreaElement>('#turn-input');
    if (!input) return;
    input.value = item.content;
    input.focus();
  });
}

function dismissFailedTurn(id: string): void {
  state.failedOutbox = state.failedOutbox.filter((entry) => entry.id !== id);
  saveFailedOutbox();
  render();
}

function compactErrorText(error: unknown, limit = DESKTOP_ERROR_VISIBLE_CHARS): string {
  const raw = typeof error === 'string' ? error : String(error ?? 'Unknown error');
  if (raw.length <= limit) return raw;
  const omitted = raw.length - limit;
  return `${raw.slice(0, limit)}\n\n… truncated ${omitted.toLocaleString()} characters. Full bridge stderr/errors are written to the Desktop bridge log when available.`;
}

function setError(error: unknown, fallback = 'Bridge problem'): void {
  const raw = typeof error === 'string' && error.trim() ? error : String(error ?? fallback);
  state.errorDetails = raw;
  state.error = compactErrorText(raw);
  if (raw.length > DESKTOP_ERROR_VISIBLE_CHARS) {
    recordDesktopPerf('error_truncated', { rawChars: raw.length, visibleChars: state.error.length });
  }
}

function clearError(): void {
  state.error = '';
  state.errorDetails = '';
}

function bridgeEventDisplayPayload(event: BridgeEvent): unknown {
  const payload = event.payload;
  if (payload === undefined || payload === null) return payload ?? {};
  const text = JSON.stringify(payload, null, 2);
  if (text.length <= DESKTOP_ERROR_WORK_CHARS) return payload;
  return {
    summary: compactErrorText(text, DESKTOP_ERROR_WORK_CHARS),
    truncated: true,
    rawChars: text.length,
  };
}

function runtimeDangerousBypassEnabled(): boolean {
  return Boolean(
    state.runtimeStatus?.dangerously_bypass_approvals_and_sandbox
    || state.runtimeStatus?.dangerous_bypass
    || state.runtimeStatus?.dangerousBypass
  );
}

function startupDangerousBypassRequested(): boolean {
  return Boolean(state.settings.dangerousBypass);
}

function pendingApprovalCount(): number {
  return Array.isArray(state.approvals) ? state.approvals.length : 0;
}

function isApprovalPaused(): boolean {
  return state.approvalPaused || pendingApprovalCount() > 0;
}

function canSendChatTurn(): boolean {
  return state.bridgeRunning && !state.busy && !isApprovalPaused();
}

function setApprovalsFromBridge(approvals: any[]): void {
  state.approvals = Array.isArray(approvals) ? approvals : [];
  state.approvalPaused = state.approvals.length > 0;
}

function nextId(prefix: string): string {
  state.requestCounter += 1;
  return `desktop-${prefix}-${state.requestCounter}`;
}

function recordDesktopPerf(name: string, payload: Record<string, unknown>): void {
  state.events.push({ type: 'desktop.perf', payload: { name, ...payload } });
  if (state.events.length > 600) state.events.splice(0, state.events.length - 600);
}

async function send(method: string, params: Record<string, unknown> = {}, prefix = method): Promise<void> {
  const request: BridgeRequest = { id: nextId(prefix.replace(/[^a-z0-9]+/gi, '-')), method, params };
  const startedAt = performance.now();
  await invoke('bridge_send', { request });
  const elapsedMs = Math.round(performance.now() - startedAt);
  if (method === 'turn.send' || method === 'command.invoke' || elapsedMs >= 250) {
    recordDesktopPerf('bridge_send', { method, id: request.id, elapsedMs });
  }
}

function requestUpdate(method: string, params: Record<string, unknown> = {}, prefix = method): void {
  void send(method, params, prefix).catch(error => {
    setError(error);
    requestRender();
  });
}

async function startBridge(): Promise<void> {
  clearError();
  saveSettings();
  try {
    const status = await invoke<BridgeStatus>('bridge_start', { request: compactSettings() });
    await activateBridge(status);
  } catch (error) {
    state.bridgeRunning = false;
    state.bridgePid = null;
    setError(error);
    state.activePanel = 'settings';
    render();
  }
}

async function restartBridge(): Promise<void> {
  clearError();
  state.bridgeStopping = true;
  saveSettings();
  render();
  try {
    const status = await invoke<BridgeStatus>('bridge_restart', { request: compactSettings() });
    state.bridgeStopping = false;
    state.session = null;
    state.messages = [];
    state.pendingAssistant = '';
    state.busy = false;
    state.sessions = [];
    state.sessionListWorkspace = '';
    setApprovalsFromBridge([]);
    await activateBridge(status);
  } catch (error) {
    state.bridgeStopping = false;
    state.bridgeRunning = false;
    state.bridgePid = null;
    setError(error);
    state.activePanel = 'settings';
    render();
  }
}

async function activateBridge(status: BridgeStatus): Promise<void> {
  state.bridgeRunning = status.running;
  state.bridgePid = status.pid ?? null;
  if (!status.running) return;
  render();
  await send('initialize', {}, 'initialize');
  await refreshEverything();
}

function compactSettings(): StartBridgeRequest {
  const result: StartBridgeRequest = {};
  for (const [key, value] of Object.entries(state.settings)) {
    if (key === 'autoStart') continue;
    if (typeof value === 'string' && value.trim() !== '') (result as any)[key] = value.trim();
    else if (typeof value === 'boolean') (result as any)[key] = value;
  }
  return result;
}

async function stopBridge(): Promise<void> {
  state.bridgeStopping = true;
  render();
  try {
    const result = await invoke<BridgeStopResult>('bridge_stop');
    state.lastStopResult = result;
    state.events.push({ type: 'desktop.bridge.stopped', payload: result });
  } catch (error) {
    setError(error);
  }
  state.bridgeStopping = false;
  state.bridgeRunning = false;
  state.bridgePid = null;
  state.session = null;
  state.messages = [];
  state.pendingAssistant = '';
  state.busy = false;
  state.sessions = [];
  state.sessionListWorkspace = '';
  setApprovalsFromBridge([]);
  render();
}

async function refreshStatus(): Promise<void> {
  try {
    const status = await invoke<BridgeStatus>('bridge_status');
    state.bridgeRunning = status.running;
    state.bridgePid = status.pid ?? null;
  } catch (error) {
    state.bridgeRunning = false;
    state.bridgePid = null;
    setError(error);
  }
}

async function refreshEverything(): Promise<void> {
  if (!state.bridgeRunning) return;
  await refreshSessionIndependentState();
  visiblePanelIds().forEach(refreshPanelData);
}

async function refreshSessionIndependentState(): Promise<void> {
  if (!state.bridgeRunning) return;
  await Promise.allSettled([
    send('session.status', {}, 'status'),
    send('session.messages', {}, 'messages'),
    send('approvals.list', {}, 'approvals'),
    send('runtime.status', {}, 'runtime'),
  ]);
}

async function pollBridge(): Promise<void> {
  if (canvasInteraction) return;
  if (!state.bridgeRunning) {
    const lastError = state.error;
    await refreshStatus();
    if (state.bridgeRunning || state.error !== lastError) requestRender();
    return;
  }
  try {
    const lines = await invoke<string[]>('bridge_poll');
    let shouldRender = false;
    for (const line of lines) {
      try { shouldRender = handleEvent(JSON.parse(line)) || shouldRender; }
      catch { shouldRender = handleEvent({ type: 'bridge.raw', payload: { line } }) || shouldRender; }
    }
    const now = Date.now();
    if (now - lastStatusRefreshAt >= BRIDGE_STATUS_REFRESH_MS) {
      lastStatusRefreshAt = now;
      await refreshStatus();
      if (!state.bridgeRunning) shouldRender = true;
    }
    if (shouldRender && !canvasInteraction) requestRender();
  } catch (error) {
    setError(error);
    requestRender();
  }
}

function handleEvent(event: BridgeEvent): boolean {
  let needsRender = true;
  if (!event.type && event.payload === undefined && (event as any).error) {
    event = {
      type: 'bridge.response.error',
      id: event.id,
      payload: (event as any).error,
    };
  }
  state.events.push(event);
  if (state.events.length > 600) state.events.splice(0, state.events.length - 600);
  const bridgedMethod = event.payload?.method;
  if (typeof bridgedMethod === 'string' && bridgedMethod.trim()) {
    state.methodOutputs[bridgedMethod] = event.payload;
  }

  switch (event.type) {
    case 'desktop.bridge.spawned':
      needsRender = false;
      break;
    case 'desktop.bridge.exited':
      state.bridgeRunning = false;
      state.bridgePid = null;
      state.busy = false;
      setError(`Bridge exited: ${event.payload?.status ?? 'unknown status'}`);
      break;
    case 'desktop.bridge.error':
      state.bridgeRunning = false;
      state.bridgePid = null;
      state.busy = false;
      setError(event.payload?.message ?? 'bridge error');
      break;
    case 'server.ready':
    case 'session.status':
    case 'session.started':
      state.session = event.payload;
      break;
    case 'session.messages':
      state.messages = normalizeMessages(event.payload?.messages ?? event.payload ?? []);
      if (!isApprovalPaused()) state.pendingAssistant = '';
      break;
    case 'session.list':
      state.sessions = Array.isArray(event.payload?.sessions) ? event.payload.sessions : [];
      state.sessionListWorkspace = event.payload?.workspace ?? '';
      break;
    case 'session.loaded':
      state.session = event.payload?.session ?? state.session;
      state.busy = false;
      state.pendingAssistant = '';
      clearError();
      state.activePanel = 'chat';
      scrollChatToBottomOnNextRender();
      state.messages.push({ role: 'system', content: event.payload?.output ?? 'Session loaded.' });
      void refreshCurrentSessionContext();
      break;
    case 'turn.started':
      state.busy = true;
      state.pendingAssistant = '';
      break;
    case 'content.delta':
      state.pendingAssistant += event.payload?.text ?? '';
      scheduleStreamingRender();
      needsRender = false;
      break;
    case 'turn.completed':
      state.busy = false;
      if (state.pendingAssistant.trim()) state.messages.push({ role: 'assistant', content: state.pendingAssistant });
      state.pendingAssistant = '';
      requestUpdate('session.messages', {}, 'messages');
      requestUpdate('session.status', {}, 'status');
      break;
    case 'turn.failed':
      state.busy = false;
      if (hasPendingApprovals(event)) {
        clearError();
      } else {
        setError(eventMessage(event, 'turn failed'));
      }
      break;
    case 'approval.required':
      state.busy = false;
      clearError();
      setApprovalsFromBridge(event.payload?.approvals ?? state.approvals);
      state.session = event.payload?.session ?? state.session;
      if (state.approvals.length) {
        const first = state.approvals[0];
        state.approvalFeedback = {
          id: String(first?.id ?? 'approval'),
          status: 'pending',
          method: 'approval.required',
          message: `${state.approvals.length} approval${state.approvals.length === 1 ? '' : 's'} waiting for your decision.`,
          updatedAt: Date.now(),
        };
      }
      void refreshApprovalRelatedStateThrottled();
      break;
    case 'approvals.list':
      setApprovalsFromBridge(event.payload?.approvals ?? []);
      state.session = event.payload?.session ?? state.session;
      pruneApprovalActionState();
      break;
    case 'approvals.updated':
      handleApprovalsUpdated(event.payload);
      break;
    case 'approval.executed':
      handleApprovalExecuted(event.payload);
      break;
    case 'tools.list':
      state.tools = event.payload?.tools ?? [];
      needsRender = state.activePanel === 'tools' || visiblePanelIds().has('tools');
      break;
    case 'providers.list':
      state.providers = event.payload?.providers ?? event.payload?.availability ?? [];
      needsRender = state.activePanel === 'providers' || visiblePanelIds().has('providers');
      break;
    case 'models.list':
    case 'model.list':
      state.models = event.payload?.models ?? [];
      needsRender = state.activePanel === 'providers' || visiblePanelIds().has('providers');
      break;
    case 'agents.list':
      state.agents = event.payload?.agents ?? [];
      needsRender = state.activePanel === 'providers' || visiblePanelIds().has('providers');
      break;
    case 'commands.list':
      state.commands = event.payload?.commands ?? [];
      needsRender = state.activePanel === 'commands' || visiblePanelIds().has('commands');
      break;
    case 'bridge.capabilities':
      state.capabilities = event.payload ?? null;
      needsRender = state.activePanel === 'capabilities' || visiblePanelIds().has('capabilities');
      break;
    case 'runtime.status':
      state.runtimeStatus = event.payload ?? null;
      needsRender = state.activePanel === 'runtime' || visiblePanelIds().has('runtime');
      break;
    case 'hbse.onboarding.providers':
      state.hbseOnboarding = event.payload ?? null;
      needsRender = state.activePanel === 'openai' || visiblePanelIds().has('openai');
      break;
    case 'openai.compat.info':
      state.openaiCompat = event.payload ?? null;
      needsRender = state.activePanel === 'openai' || visiblePanelIds().has('openai');
      break;
    case 'command.completed':
      state.session = event.payload?.session ?? state.session;
      state.messages.push({
        role: 'command',
        content: `${event.payload?.command ?? 'command'}\n\n${event.payload?.output ?? ''}`.trim(),
      });
      state.pendingAssistant = '';
      requestUpdate('session.status', {}, 'status');
      break;
    case 'provider.selected':
      if (hasVisiblePanel('providers')) requestUpdate('models.list');
      state.session = event.payload?.session ?? state.session;
      void refreshSessionIndependentState();
      break;
    case 'model.selected':
    case 'agent.selected':
    case 'effort.updated':
    case 'fast.updated':
    case 'toolLimit.updated':
      state.session = event.payload?.session ?? state.session;
      void refreshSessionIndependentState();
      break;
    case 'diff.current':
      state.diff = event.payload?.diff ?? event.payload?.markdown ?? event.payload?.output ?? JSON.stringify(event.payload, null, 2);
      needsRender = state.activePanel === 'diff' || visiblePanelIds().has('diff');
      break;
    case 'memory.status':
      state.memory = event.payload?.output ?? event.payload?.status ?? JSON.stringify(event.payload, null, 2);
      needsRender = state.activePanel === 'memory' || visiblePanelIds().has('memory');
      break;
    case 'system.prompt':
      state.systemPrompt = event.payload?.prompt ?? event.payload?.system_prompt ?? JSON.stringify(event.payload, null, 2);
      needsRender = state.activePanel === 'system' || visiblePanelIds().has('system');
      break;
    case 'bridge.response.error':
    case 'error':
      setError(eventMessage(event, JSON.stringify(event.payload)));
      break;
  }
  return needsRender;
}

function eventMessage(event: BridgeEvent, fallback: string): string {
  const payload = event.payload;
  if (!payload || typeof payload !== 'object') return fallback;
  const direct = payload.message ?? payload.error;
  if (typeof direct === 'string' && direct.trim()) return direct;
  if (direct && typeof direct === 'object') {
    const nested = direct.message ?? direct.error;
    if (typeof nested === 'string' && nested.trim()) return nested;
  }
  return fallback;
}

function normalizeMessages(value: any[]): Message[] {
  if (!Array.isArray(value)) return [];
  return value.map((item) => {
    if (typeof item === 'string') return { role: 'message', content: item };
    return {
      role: item.role ?? item.kind ?? item.author ?? 'message',
      content: item.content ?? item.text ?? item.markdown ?? JSON.stringify(item, null, 2),
      timestamp: item.timestamp ?? item.created_at,
    };
  });
}

async function sendTurn(): Promise<void> {
  const input = document.querySelector<HTMLTextAreaElement>('#turn-input');
  const content = input?.value.trim() ?? state.chatDraft.trim();
  if (!content || !canSendChatTurn()) return;
  if (input) input.value = '';
  saveChatDraft('');
  clearError();
  if (content.startsWith('/')) {
    state.messages.push({ role: 'command', content });
    const turnStartedAt = performance.now();
    try {
      const sendPromise = send('command.invoke', { command: content }, 'command');
      requestRender();
      await sendPromise;
      recordDesktopPerf('command_send_queued', { elapsedMs: Math.round(performance.now() - turnStartedAt) });
    } catch (error) {
      rememberFailedTurn(content, 'command', error);
      saveChatDraft(content);
      if (input) input.value = content;
      setError(error);
      requestRender();
    }
    return;
  }
  state.messages.push({ role: 'user', content });
  state.busy = true;
  state.pendingAssistant = '';
  scrollChatToBottomOnNextRender();
  const turnStartedAt = performance.now();
  try {
    const sendPromise = send('turn.send', { content }, 'turn');
    requestRender();
    await sendPromise;
    recordDesktopPerf('chat_send_queued', { elapsedMs: Math.round(performance.now() - turnStartedAt) });
  } catch (error) {
    state.busy = false;
    rememberFailedTurn(content, 'chat', error);
    saveChatDraft(content);
    if (input) input.value = content;
    setError(error);
    requestRender();
  }
}

async function refreshSessions(): Promise<void> {
  if (!state.bridgeRunning) return;
  state.sessionListWorkspace = String(state.session?.workspace ?? state.settings.workspace ?? '');
  await send('session.list', {}, 'sessions');
}

async function refreshCurrentSessionContext(): Promise<void> {
  if (!state.bridgeRunning) return;
  await Promise.allSettled([
    send('session.status', {}, 'status'),
    send('session.messages', {}, 'messages'),
    send('approvals.list', {}, 'approvals'),
  ]);
}

async function loadSession(id: string): Promise<void> {
  const sessionId = id.trim();
  if (!sessionId || !state.bridgeRunning || state.busy) return;
  clearError();
  state.busy = true;
  state.pendingAssistant = '';
  render();
  try {
    await send('session.load', { id: sessionId }, 'session-load');
  } catch (error) {
    state.busy = false;
    setError(error);
    requestRender();
  }
}

function setPanel(panel: string): void {
  if (!isPanelId(panel)) return;
  if (canvasMode) return addOrFocusModule(panel);
  state.activePanel = panel;
  render();
  refreshPanelData(panel);
}

async function approve(id: string, method: string): Promise<void> {
  if (!id.trim() || !state.bridgeRunning) return;
  clearError();
  const previousApprovals = state.approvals;
  const approval = state.approvals.find((item) => String(item?.id ?? '') === id);
  const feedback: ApprovalFeedback = {
    id,
    method,
    status: 'pending',
    message: approvalActionStartedMessage(method, approval),
    updatedAt: Date.now(),
  };
  state.approvalActions[id] = feedback;
  state.approvalFeedback = feedback;
  setApprovalsFromBridge(state.approvals.filter((item) => String(item?.id ?? '') !== id));
  render();
  try {
    await send(method, { id }, 'approval');
  } catch (error) {
    setApprovalsFromBridge(previousApprovals);
    const failed: ApprovalFeedback = {
      id,
      method,
      status: 'error',
      message: `Approval request failed before reaching the bridge: ${String(error)}`,
      updatedAt: Date.now(),
    };
    state.approvalActions[id] = failed;
    state.approvalFeedback = failed;
    setError(failed.message);
    render();
  }
}

function approvalActionStartedMessage(method: string, approval: any): string {
  const toolName = approval?.tool_name ?? approval?.toolName ?? 'approval request';
  if (method === 'approvals.deny') return `Denying ${toolName}…`;
  if (method === 'approvals.approveSessionAndExecute') return `Approving ${toolName} for this session and executing it…`;
  if (method === 'approvals.approveOnceAndExecute') return `Approving ${toolName} once and executing it…`;
  return `Updating ${toolName}…`;
}

async function refreshApprovalRelatedState(): Promise<void> {
  await Promise.allSettled([
    send('approvals.list', {}, 'approvals'),
    send('session.status', {}, 'status'),
  ]);
}

async function refreshApprovalRelatedStateThrottled(): Promise<void> {
  const now = Date.now();
  if (approvalRefreshInFlight || now - lastApprovalRefreshAt < APPROVAL_REFRESH_THROTTLE_MS) return;
  approvalRefreshInFlight = true;
  lastApprovalRefreshAt = now;
  try {
    await refreshApprovalRelatedState();
  } finally {
    approvalRefreshInFlight = false;
  }
}

function pruneApprovalActionState(): void {
  const pendingIds = new Set(state.approvals.map((approval) => String(approval?.id ?? '')).filter(Boolean));
  for (const [id, feedback] of Object.entries(state.approvalActions)) {
    if (!pendingIds.has(id) && feedback.status === 'pending') continue;
    if (!pendingIds.has(id) && Date.now() - feedback.updatedAt > 30_000) delete state.approvalActions[id];
  }
}

function handleApprovalExecuted(payload: any): void {
  const approval = payload?.approval;
  const active = mostRecentApprovalAction();
  const id = String(approval?.id ?? payload?.id ?? active?.id ?? 'approval');
  const error = approvalExecutionError(payload?.observation);
  const feedback: ApprovalFeedback = {
    id,
    method: 'approval.executed',
    status: payload?.ok && !error ? 'success' : 'error',
    message: approvalExecutionMessage(payload),
    updatedAt: Date.now(),
  };
  setApprovalsFromBridge(payload?.approvals ?? []);
  state.session = payload?.session ?? state.session;
  if (error) setError(error); else clearError();
  state.approvalActions[id] = feedback;
  state.approvalFeedback = feedback;
  state.messages.push({
    role: feedback.status === 'error' ? 'system' : 'assistant',
    content: feedback.message,
  });
  scrollChatToBottomOnNextRender();
}

function handleApprovalsUpdated(payload: any): void {
  setApprovalsFromBridge(payload?.approvals ?? []);
  state.session = payload?.session ?? state.session;
  const active = mostRecentApprovalAction();
  if (active && active.method === 'approvals.deny') {
    const feedback: ApprovalFeedback = {
      ...active,
      status: payload?.ok === false ? 'error' : 'denied',
      message: payload?.ok === false ? 'Approval denial was not applied.' : 'Approval denied. Pending approval list refreshed.',
      updatedAt: Date.now(),
    };
    state.approvalActions[feedback.id] = feedback;
    state.approvalFeedback = feedback;
  }
  pruneApprovalActionState();
}

function mostRecentApprovalAction(): ApprovalFeedback | null {
  return Object.values(state.approvalActions)
    .sort((left, right) => right.updatedAt - left.updatedAt)[0] ?? null;
}

function hasPendingApprovals(event: BridgeEvent): boolean {
  const approvals = event.payload?.approvals ?? event.payload?.session?.pending_approvals;
  if (Array.isArray(approvals)) return approvals.length > 0;
  if (typeof approvals === 'number') return approvals > 0;
  const message = eventMessage(event, '').toLowerCase();
  return message.includes('approvalrequired') || message.includes('approval required') || message.includes('approval_id=');
}

function approvalExecutionError(observation: unknown): string | null {
  if (!observation || typeof observation !== 'object') return null;
  const value = observation as { ok?: unknown; error?: unknown; content?: unknown };
  if (value.ok !== false && !value.error) return null;
  const error = typeof value.error === 'string' ? value.error : 'Approved tool execution failed';
  const content = typeof value.content === 'string' ? value.content : '';
  return [error, content].filter(Boolean).join(': ');
}

function approvalExecutionMessage(payload: any): string {
  const approval = payload?.approval;
  const observation = payload?.observation;
  const toolName = approval?.tool_name ?? approval?.toolName ?? 'approved tool';
  if (!payload?.ok) return `Approval was not applied. The request may already be gone or was resolved elsewhere.`;
  if (payload?.continued) return `Approved ${toolName}; resuming the model turn so the approved tool result goes back into chat.`;
  if (!observation || typeof observation !== 'object') return `Approved and executed ${toolName}.`;
  const status = observation.ok === false ? 'failed' : 'completed';
  const content = typeof observation.content === 'string' && observation.content.trim()
    ? `

${observation.content.trim()}`
    : '';
  return `Approved ${toolName}; execution ${status}.${content}`;
}

async function selectProvider(provider: string): Promise<void> {
  await send('provider.select', { provider }, 'provider');
}

async function selectModel(model: string): Promise<void> {
  await send('model.select', { model }, 'model');
}

async function selectAgent(agent: string): Promise<void> {
  await send('agent.select', { agent }, 'agent');
}

async function runCommandValue(command: string): Promise<void> {
  if (!command.trim()) return;
  await send('command.invoke', { command }, 'command');
}

async function callBridgeMethod(method: string, params: Record<string, unknown> = {}): Promise<void> {
  if (!method.trim() || !state.bridgeRunning) return;
  state.selectedBridgeMethod = method;
  await send(method, params, method);
}

function nativeMethodNames(): string[] {
  const methods = state.capabilities?.native_methods;
  return Array.isArray(methods) ? methods.map(String) : [];
}

function commandBackedMethodNames(): string[] {
  const methods = state.capabilities?.command_backed_methods;
  if (!Array.isArray(methods)) return [];
  return methods.map((method: any) => typeof method === 'string' ? method : String(method?.method ?? '')).filter(Boolean);
}

function hasNativeMethod(method: string): boolean {
  return nativeMethodNames().includes(method);
}

function hasCommandBackedMethod(method: string): boolean {
  return commandBackedMethodNames().includes(method);
}

function hasBridgeMethod(method: string): boolean {
  if (!state.capabilities) return true;
  return hasNativeMethod(method) || hasCommandBackedMethod(method) || method === 'command.invoke';
}

function bridgeMethodDisabledAttr(method: string): string {
  return hasBridgeMethod(method) ? '' : 'disabled title="Bridge capability not reported by app-server"';
}

async function callBridgeMethodFromWorkbench(method: string): Promise<void> {
  state.selectedBridgeMethod = method;
  const params = bridgeMethodParamsFromDraft();
  await callBridgeMethod(method, params);
}

function bridgeMethodParamsFromDraft(): Record<string, unknown> {
  const draft = state.bridgeDraft;
  const params: Record<string, unknown> = {};
  for (const key of ['raw', 'query', 'id', 'name', 'path', 'value', 'target', 'scope'] as const) {
    const value = draft[key].trim();
    if (value) params[key] = value;
  }
  const limit = Number.parseInt(draft.limit, 10);
  if (Number.isFinite(limit) && limit > 0) params.limit = limit;
  if (draft.global) params.global = true;
  return params;
}

async function setFastMode(enabled: boolean): Promise<void> {
  await send('fast.set', { enabled }, 'fast');
}

async function setEffort(effort: string): Promise<void> {
  await send('effort.set', { effort }, 'effort');
}

async function setToolLimit(value: string): Promise<void> {
  await send('toolLimit.set', { value }, 'tool-limit');
}

function captureChatScrollSnapshot(): ChatScrollSnapshot | null {
  const surface = document.querySelector<HTMLDivElement>('#chat-scroll-surface');
  if (!surface) return null;
  const bottomOffset = surface.scrollHeight - surface.scrollTop - surface.clientHeight;
  return {
    scrollTop: surface.scrollTop,
    shouldStickToBottom: forceChatScrollToBottom || bottomOffset <= CHAT_SCROLL_STICKY_THRESHOLD_PX,
  };
}

function restoreChatScroll(snapshot: ChatScrollSnapshot | null): void {
  chatResize?.disconnect();
  const surface = document.querySelector<HTMLDivElement>('#chat-scroll-surface');
  if (!surface) return;
  // Restore before paint so streaming updates never briefly show the first message.
  let following = !snapshot || snapshot.shouldStickToBottom;
  surface.scrollTop = following ? surface.scrollHeight : (snapshot?.scrollTop ?? 0);
  // A resize can rewrap the entire conversation or change the editor height.
  surface.addEventListener('scroll', () => {
    following = surface.scrollHeight - surface.clientHeight - surface.scrollTop <= CHAT_SCROLL_STICKY_THRESHOLD_PX;
  });
  chatResize = new ResizeObserver(() => {
    if (following) surface.scrollTop = surface.scrollHeight;
  });
  chatResize.observe(surface);
  followStreamingCodeBlocks();
  forceChatScrollToBottom = false;
}

function followStreamingCodeBlocks(): void {
  if (!state.pendingAssistant) return;
  const pendingMessage = document.querySelector<HTMLElement>('#pending-assistant-message');
  if (!pendingMessage) return;
  pendingMessage.querySelectorAll<HTMLPreElement>('.vv-chat-code-block pre').forEach((codeBlock) => {
    codeBlock.scrollTop = codeBlock.scrollHeight;
  });
}

function captureCanvasScrollSnapshot(): CanvasScrollSnapshot | null {
  const surface = document.querySelector<HTMLDivElement>('#canvas-surface');
  if (!surface) return null;
  return {
    scrollLeft: surface.scrollLeft,
    scrollTop: surface.scrollTop,
    tabId: surface.dataset.canvasTab ?? '',
  };
}

function restoreCanvasScroll(snapshot: CanvasScrollSnapshot | null): void {
  if (!snapshot) return;
  const apply = () => {
    const surface = document.querySelector<HTMLDivElement>('#canvas-surface');
    if (!surface || surface.dataset.canvasTab !== snapshot.tabId) return;
    surface.scrollLeft = Math.max(0, Math.min(snapshot.scrollLeft, surface.scrollWidth - surface.clientWidth));
    surface.scrollTop = Math.max(0, Math.min(snapshot.scrollTop, surface.scrollHeight - surface.clientHeight));
  };
  apply();
  requestAnimationFrame(apply);
}

function scrollChatToBottomOnNextRender(): void {
  forceChatScrollToBottom = true;
}

function render(): void {
  const renderStartedAt = performance.now();
  const chatScrollSnapshot = captureChatScrollSnapshot();
  const canvasScrollSnapshot = captureCanvasScrollSnapshot();
  refreshLayoutStorageScope();
  const focused = document.activeElement;
  const field = focused instanceof HTMLInputElement || focused instanceof HTMLTextAreaElement ? focused : null;
  const previousSettings = app.querySelector<HTMLFormElement>('#settings-form[data-edited]');
  const railScroll = app.querySelector('nav')?.scrollTop ?? 0;
  // Detached elements report zero scroll offsets after the DOM is replaced.
  const page = app.querySelector<HTMLElement>('.page');
  const pageScroll = page?.scrollTop ?? 0;
  const scrollFocus = focused?.matches('#chat-scroll-surface, .page, [data-explorer-list]') ? focused : null;
  const listScroll = page?.querySelector('[data-explorer-list]')?.scrollTop ?? 0;
  app.innerHTML = `
    <div class="workspace ${hideRail ? 'compact' : ''}">
      ${hideRail ? '' : navigation(state.activePanel, state.approvals.length)}
      <main>
        ${renderTopBar()}
        <section class="workspace-body">
          <div class="workspace-notices vv-scrollbar">
            ${state.error ? renderError() : ''}
            ${renderApprovalToast()}
          </div>
          ${renderPanel()}
        </section>
        ${renderFooterRail()}
      </main>
    </div>
  `;
  // Native inputs retain pending edits while events and bridge status arrive.
  if (previousSettings) app.querySelector('#settings-form')?.replaceWith(previousSettings);
  app.querySelector('nav')?.scrollTo(0, railScroll);
  if (page?.dataset.panelRoot === state.activePanel) {
    app.querySelector('.page')?.scrollTo(0, pageScroll);
    app.querySelector('[data-explorer-list]')?.scrollTo(0, listScroll);
  }
  if (scrollFocus?.id === 'chat-scroll-surface') {
    app.querySelector<HTMLElement>('#chat-scroll-surface')?.focus({ preventScroll: true });
  } else if (scrollFocus && page?.dataset.panelRoot === state.activePanel) {
    app.querySelector<HTMLElement>(scrollFocus === page ? '.page' : '[data-explorer-list]')?.focus({ preventScroll: true });
  }
  if (field && (field.id || field.name)) {
    const selector = field.id ? '#' + cssEscape(field.id) : '[name="' + cssEscape(field.name) + '"]';
    const next = app.querySelector<HTMLInputElement | HTMLTextAreaElement>(
      field.type === 'radio' ? selector + ':checked' : selector,
    );
    if (next) {
      next.focus({ preventScroll: true });
      if (field.selectionStart !== null) next.setSelectionRange(field.selectionStart, field.selectionEnd);
    }
  }
  restoreChatScroll(chatScrollSnapshot);
  restoreCanvasScroll(canvasScrollSnapshot);
  const elapsedMs = Math.round(performance.now() - renderStartedAt);
  if (elapsedMs >= SLOW_RENDER_WARN_MS) recordDesktopPerf('render_slow', { elapsedMs, activePanel: state.activePanel, modules: currentLayout().modules.length });
}

function requestRender(): void {
  if (renderScheduled) return;
  renderScheduled = true;
  requestAnimationFrame(() => {
    renderScheduled = false;
    if (!canvasInteraction) render();
  });
}

function scheduleStreamingRender(): void {
  if (!hasVisiblePanel('chat') || streamingRenderScheduled || canvasInteraction) return;
  streamingRenderScheduled = true;
  window.setTimeout(() => {
    streamingRenderScheduled = false;
    if (!state.pendingAssistant || canvasInteraction) return;
    if (!updatePendingAssistantDom()) requestRender();
  }, STREAMING_RENDER_THROTTLE_MS);
}

function updatePendingAssistantDom(): boolean {
  const container = document.querySelector<HTMLElement>('#pending-assistant-message');
  if (!container) return false;
  const snapshot = captureChatScrollSnapshot();
  container.innerHTML = renderMessage({ role: 'assistant', content: state.pendingAssistant });
  followStreamingCodeBlocks();
  restoreChatScroll(snapshot);
  return true;
}

function visiblePanelIds(): Set<PanelId> {
  if (!canvasMode) return new Set([state.activePanel]);
  return new Set(currentLayout().modules
    .filter((module) => !module.collapsed)
    .map((module) => module.panelId));
}

function hasVisiblePanel(panelId: PanelId): boolean {
  return state.activePanel === panelId || visiblePanelIds().has(panelId);
}

function renderTopBar(): string {
  const online = state.bridgeRunning;
  const label = online ? 'Stop bridge' : 'Start bridge';
  return `<header class="toolbar">
    <button id="toggle-rail" title="Toggle sidebar" aria-label="Toggle sidebar" aria-expanded="${!hideRail}">${icon('sidebar')}</button>
    <button class="project" data-panel="explorer" title="Browse workspace">${icon('folder')}<span>${escapeHtml(projectName())}</span></button>
    <span class="slash">/</span><h1>${canvasMode ? 'Canvas' : panelDefinition(state.activePanel).label}</h1>
    <div class="actions">
      <button id="toggle-canvas" aria-pressed="${canvasMode}" title="Switch between focused panels and saved canvas layouts">${icon('canvas')}${canvasMode ? 'Focus' : 'Canvas'}</button>
      <button id="refresh-all" title="Refresh" aria-label="Refresh" ${online ? '' : 'disabled'}>${icon('refresh')}</button>
      <button id="restart-bridge" aria-label="Restart bridge" title="Restart bridge" ${state.bridgeStopping ? 'disabled' : ''}>${icon('restart')}</button>
      <button id="start-stop" title="${label}" aria-label="${label}" ${state.bridgeStopping ? 'disabled' : ''}>${icon(online ? 'power' : 'start')}${online ? 'Stop' : 'Start'}</button>
    </div>
  </header>`;
}

function renderFooterRail(): string {
  return `<footer class="statusbar">
    <span class="connection ${state.bridgeRunning ? 'online' : ''}" title="Bridge PID ${state.bridgePid ?? '—'}">Bridge ${state.bridgeRunning ? 'online' : 'offline'}</span>
    <span class="path">${escapeHtml(state.session?.workspace || state.settings.workspace || 'Local workspace')}</span>
    <button data-panel="work">${icon('work')}${state.busy || isApprovalPaused() ? modelWorkingLabel() : state.events.length + ' events'}</button>
    <button data-panel="approvals">${icon('approvals')}${state.approvals.length} pending</button>
  </footer>`;
}

function renderError(): string {
  const truncated = state.errorDetails && state.errorDetails.length > state.error.length;
  return `<div class="mx-auto mt-3 max-w-5xl rounded-xl border border-vv-red/45 bg-vv-red/10 p-3 text-vv-red shadow-danger"><div class="flex flex-wrap items-center justify-between gap-2"><strong>Bridge problem</strong><div class="flex flex-wrap gap-2"><button class="vv-action" id="dismiss-error">Dismiss</button><button class="vv-action vv-action-danger" id="restart-bridge-from-error">Restart bridge</button></div></div><pre class="vv-code vv-scrollbar mt-2 max-h-64 overflow-auto whitespace-pre-wrap">${escapeHtml(state.error)}</pre>${truncated ? '<p class="mt-2 text-xs text-vv-red/75">Error output was truncated to keep Desktop responsive. Check the persistent bridge log for full stderr/error text.</p>' : ''}</div>`;
}

function modelWorkingLabel(): string {
  if (isApprovalPaused()) return 'Paused for approval';
  return state.pendingAssistant.trim() ? 'Streaming response' : 'Model working';
}

function renderModelWorkingPill(label = modelWorkingLabel()): string {
  if (!state.busy && !isApprovalPaused()) return '';
  return `<span class="vv-pill vv-working-pill ${isApprovalPaused() ? 'text-vv-amber' : 'text-vv-cyan'}" role="status" aria-live="polite"><span class="vv-mini-spinner" aria-hidden="true"></span>${escapeHtml(label)}</span>`;
}

function renderModelWorkingIndicator(): string {
  if (!state.busy && !isApprovalPaused()) return '';
  const label = modelWorkingLabel();
  const detail = isApprovalPaused()
    ? 'The model turn is stopped at a human approval gate. Decide the pending approval before sending another chat turn.'
    : state.pendingAssistant.trim()
      ? 'Tokens are streaming into the assistant response.'
      : 'Waiting for the provider, tools, or approval-aware continuation to produce the next chat update.';
  return `
    <article class="vv-soft-panel vv-working-card max-w-4xl border-vv-cyan/35 bg-vv-cyan/5" role="status" aria-live="polite" aria-label="${escapeHtml(label)}">
      <div class="flex items-center gap-3 px-4 py-3">
        <span class="vv-chat-spinner" aria-hidden="true"></span>
        <div class="min-w-0">
          <div class="flex items-center gap-2 text-sm font-black text-vv-cyan">${escapeHtml(label)}<span class="vv-working-dots" aria-hidden="true"><span></span><span></span><span></span></span></div>
          <div class="mt-1 text-xs leading-5 text-vv-muted">${escapeHtml(detail)}</div>
        </div>
      </div>
    </article>`;
}

function renderApprovalToast(): string {
  const feedback = state.approvalFeedback;
  if (!feedback) return '';
  const tone = feedback.status === 'success'
    ? 'border-vv-green/45 bg-vv-green/10 text-vv-green'
    : feedback.status === 'error'
      ? 'border-vv-red/45 bg-vv-red/10 text-vv-red shadow-danger'
      : feedback.status === 'denied'
        ? 'border-vv-amber/45 bg-vv-amber/10 text-vv-amber'
        : 'border-vv-cyan/45 bg-vv-cyan/10 text-vv-cyan shadow-glow';
  const dot = feedback.status === 'success'
    ? 'bg-vv-green'
    : feedback.status === 'error'
      ? 'bg-vv-red'
      : feedback.status === 'denied'
        ? 'bg-vv-amber'
        : 'bg-vv-cyan animate-pulse';
  return `
    <div class="mx-auto mt-3 w-[calc(100%-2rem)] max-w-5xl rounded-xl border ${tone} p-3 text-sm">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex min-w-0 items-center gap-2">
          <span class="h-2.5 w-2.5 shrink-0 rounded-full ${dot}"></span>
          <span class="font-semibold">${escapeHtml(feedback.message)}</span>
        </div>
        <button class="vv-action px-2 py-1 text-[0.68rem]" id="clear-approval-feedback">Dismiss</button>
      </div>
    </div>`;
}

function renderPanel(): string {
  if (canvasMode) return renderCanvas();
  if (state.activePanel === 'chat') return renderChat();
  return `<section class="page vv-scrollbar" tabindex="0" aria-label="${escapeHtml(panelDefinition(state.activePanel).label)}" data-panel-root="${state.activePanel}">
    ${renderModuleContent(state.activePanel)}
  </section>`;
}

function renderCanvas(): string {
  const layout = currentLayout();
  const bounds = canvasBounds(layout.modules);
  return `
    <div class="grid min-h-0 flex-1 grid-rows-[auto_minmax(0,1fr)] overflow-hidden">
      ${renderLayoutTabs()}
      <div class="grid min-h-0 grid-cols-1 overflow-hidden">
        <div id="canvas-surface" data-canvas-tab="${escapeHtml(layout.id)}" class="vv-scrollbar relative min-h-0 overflow-auto bg-vv-grid [background-size:42px_42px]">
          <div id="canvas-content" class="relative" style="width:${bounds.width}px;height:${bounds.height}px;min-width:100%;min-height:100%;">
            ${layout.modules.map(renderModuleFrame).join('')}
            ${layout.modules.length ? '' : renderBlankCanvasEmpty()}
          </div>
        </div>
      </div>
    </div>`;
}

function renderLayoutTabs(): string {
  const layout = currentLayout();
  const pendingApprovals = state.approvals.length > 0;
  const dangerous = Boolean(startupDangerousBypassRequested() || runtimeDangerousBypassEnabled());
  return `
    <div class="border-b border-vv-line bg-vv-bg2/88 px-4 py-2 backdrop-blur-xl">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="vv-scrollbar flex min-w-0 flex-1 items-center gap-2 overflow-x-auto pb-1">
          ${state.layout.tabs.map((tab) => `<button class="vv-action shrink-0 ${tab.id === state.layout.activeTabId ? 'vv-action-primary' : ''}" data-layout-tab="${escapeHtml(tab.id)}">${escapeHtml(tab.name)}</button>`).join('')}
          <button class="vv-action shrink-0" id="layout-add-tab">+</button>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <span class="vv-pill ${state.bridgeRunning ? 'text-vv-green' : 'text-vv-red'}"><span class="h-2 w-2 rounded-full ${state.bridgeRunning ? 'bg-vv-green' : 'bg-vv-red'}"></span>${state.bridgeRunning ? 'Bridge online' : 'Bridge offline'}</span>
          ${pendingApprovals ? `<button class="vv-action vv-action-danger" data-module-add="approvals">${state.approvals.length} approvals</button>` : ''}
          ${dangerous ? '<span class="vv-pill text-vv-red">dangerous bypass startup mode</span>' : ''}
          <button class="vv-action" id="layout-save">Save</button>
          <button class="vv-action" id="layout-duplicate-tab">Duplicate</button>
          <button class="vv-action" id="layout-rename-tab">Rename</button>
          <button class="vv-action" id="layout-delete-tab">Delete</button>
          <button class="vv-action" id="layout-reset-tab">Reset tab</button>
        </div>
      </div>
      ${renderFailedOutboxRecovery()}
      <div class="mt-2 flex flex-wrap items-center justify-between gap-2 text-xs text-vv-muted">
        <span>${escapeHtml(layout.name)} · ${layout.modules.length} modules · drag, resize, add, and remove enabled</span>
        <label class="flex items-center gap-2"><input id="layout-snap" type="checkbox" ${state.layout.snapToGrid ? 'checked' : ''} /> snap ${state.layout.gridSize}px grid</label>
      </div>
    </div>`;
}

function canvasBounds(modules: CanvasModuleInstance[]): { width: number; height: number } {
  if (!modules.length) return { width: 1, height: 1 };
  const maxX = modules.reduce((max, module) => Math.max(max, module.x + module.width), 0);
  const maxY = modules.reduce((max, module) => Math.max(max, module.y + module.height), 0);
  return { width: Math.max(1, Math.ceil(maxX)), height: Math.max(1, Math.ceil(maxY)) };
}

function renderBlankCanvasEmpty(): string {
  return `
    <div class="absolute inset-0 grid min-h-[34rem] place-items-center p-8 text-center">
      <section class="vv-panel max-w-xl p-6 shadow-glow">
        <div class="mx-auto mb-4 grid h-14 w-14 place-items-center rounded-3xl border border-vv-line bg-vv-text/[0.045] text-2xl text-vv-cyan">▦</div>
        <h2 class="text-xl font-black">Blank canvas</h2>
        <p class="mt-2 text-sm leading-6 text-vv-muted">Add verified Vegvisir modules from the palette. Layout state is local only; bridge/runtime authority remains in Vegvisir app-server.</p>
        <button class="vv-action vv-action-primary mt-4" data-module-add="chat">Add Chat</button>
      </section>
    </div>`;
}

function renderModuleFrame(instance: CanvasModuleInstance): string {
  const panel = panelDefinition(instance.panelId);
  const mode = moduleRenderMode(instance);
  const selected = instance.z === maxModuleZ();
  const draggable = !instance.locked;
  const isApproval = instance.panelId === 'approvals' && state.approvals.length > 0;
  const isRuntimeDanger = instance.panelId === 'runtime' && Boolean(startupDangerousBypassRequested() || runtimeDangerousBypassEnabled());
  return `
    <article data-module-frame="${escapeHtml(instance.id)}" class="vv-canvas-module vv-panel absolute overflow-hidden ${selected ? 'vv-canvas-module-selected' : ''} ${instance.locked ? 'vv-canvas-module-locked' : ''} ${mode === 'compact' ? 'vv-canvas-module-compact' : ''} ${mode === 'collapsed' ? 'vv-canvas-module-collapsed' : ''} ${isApproval || isRuntimeDanger ? 'border-vv-red/60 shadow-danger' : ''}" style="left:${instance.x}px;top:${instance.y}px;width:${instance.width}px;height:${instance.height}px;z-index:${instance.z};">
      <header class="vv-canvas-module-header ${draggable ? 'vv-canvas-module-draggable' : ''} flex select-none items-center justify-between gap-2 border-b border-vv-line bg-vv-inset/32 px-3 py-2" data-module-drag="${escapeHtml(instance.id)}">
        <div class="flex min-w-0 items-center gap-2">
          <span class="grid h-7 w-7 shrink-0 place-items-center rounded-lg border border-vv-line bg-vv-text/[0.045] text-vv-cyan">${panel.icon}</span>
          <div class="min-w-0">
            <h3 class="truncate text-sm font-black">${escapeHtml(instance.title)}</h3>
            <p class="truncate text-[0.68rem] text-vv-muted">${escapeHtml(panel.hint)}${instance.locked ? ' · locked' : ''}</p>
          </div>
        </div>
        <div class="flex shrink-0 items-center gap-1">
          <button class="vv-action px-2 py-1 text-[0.65rem]" data-module-focus="${escapeHtml(instance.id)}">Focus</button>
          <button class="vv-action px-2 py-1 text-[0.65rem]" data-module-collapse="${escapeHtml(instance.id)}">${mode === 'collapsed' ? '□' : '—'}</button>
          <button class="vv-action px-2 py-1 text-[0.65rem]" data-module-lock="${escapeHtml(instance.id)}">${instance.locked ? '🔒' : '◇'}</button>
          <button class="vv-action vv-action-danger px-2 py-1 text-[0.65rem]" data-module-remove="${escapeHtml(instance.id)}">×</button>
        </div>
      </header>
      ${mode === 'collapsed' ? '' : `<div class="vv-scrollbar h-[calc(100%-2.95rem)] overflow-auto p-3 ${mode === 'compact' ? 'bg-vv-inset/10' : ''}" data-panel-root="${escapeHtml(instance.panelId)}">${mode === 'compact' ? renderModuleCompact(instance.panelId) : renderModuleContent(instance.panelId)}</div>`}
      ${draggable ? `<div class="vv-canvas-resize-handle" data-module-resize="${escapeHtml(instance.id)}" title="Resize module"></div>` : ''}
    </article>`;
}

function moduleRenderMode(instance: CanvasModuleInstance): 'full' | 'compact' | 'collapsed' {
  if (instance.collapsed || instance.height < 96) return 'collapsed';
  if (instance.width < 380 || instance.height < 260) return 'compact';
  return 'full';
}

function renderModuleContent(panelId: PanelId): string {
  switch (panelId) {
    case 'explorer': return renderExplorer();
    case 'chat': return renderChat();
    case 'sessions': return renderSessions();
    case 'work': return renderWork();
    case 'approvals': return renderApprovals();
    case 'tools': return renderTools();
    case 'providers': return renderProviders();
    case 'capabilities': return renderCapabilities();
    case 'commands': return renderCommands();
    case 'runtime': return renderRuntime();
    case 'openai': return renderOpenAiBridge();
    case 'diff': return renderPre(state.diff || 'No diff loaded.');
    case 'memory': return renderMemoryWorkbench();
    case 'skills': return renderSkillsWorkbench();
    case 'integrations': return renderIntegrationsWorkbench();
    case 'evidence': return renderEvidenceWorkbench();
    case 'system': return renderSystem();
    case 'settings': return renderSettings();
  }
}

function renderModuleCompact(panelId: PanelId): string {
  const text = moduleSummary(panelId);
  return `<div class="space-y-3 text-sm leading-6 text-vv-muted"><p>${escapeHtml(text)}</p><button class="vv-action" data-module-open-full="${panelId}">Open / focus full module</button></div>`;
}

function moduleSummary(panelId: PanelId): string {
  switch (panelId) {
    case 'explorer': return `${state.fileExplorer.path || state.settings.workspace || 'home'} · ${state.fileExplorer.entries.length} entries`;
    case 'chat': return `${state.busy ? 'Busy' : 'Ready'} · ${state.messages.length} messages${state.pendingAssistant ? ' · streaming' : ''}`;
    case 'sessions': return `${state.sessions.length} sessions loaded`;
    case 'work': return `${state.events.length} bridge events`;
    case 'approvals': return `${state.approvals.length} pending approvals`;
    case 'tools': return `${state.tools.length} tools loaded`;
    case 'providers': return `Provider ${state.session?.provider ?? state.settings.provider ?? 'default'} · Model ${state.session?.model ?? state.settings.model ?? 'default'} · ${state.agents.length} agents`;
    case 'capabilities': return `${state.capabilities?.native_methods?.length ?? 0} native methods · ${state.capabilities?.command_backed_methods?.length ?? 0} command-backed methods`;
    case 'commands': return `${state.commands.length} slash commands loaded`;
    case 'runtime': return `${state.bridgeRunning ? 'Bridge online' : 'Bridge offline'} · ${state.busy ? 'working' : 'ready'} · ${startupDangerousBypassRequested() || runtimeDangerousBypassEnabled() ? 'dangerous startup bypass set' : 'policy gated'}`;
    case 'openai': return state.openaiCompat ? 'OpenAI-compatible metadata loaded; credentials remain behind Vegvisir/HBSE.' : 'OpenAI-compatible metadata not loaded.';
    case 'diff': return state.diff ? 'Diff loaded' : 'No diff loaded';
    case 'memory': return state.memory || methodOutputText('memory.status') ? 'Memory status output loaded' : 'Memory output not loaded';
    case 'skills': return methodOutputText('skills.status') ? 'Skills output loaded' : 'Skills output not loaded';
    case 'integrations': return [methodOutputText('mcp.status'), methodOutputText('hbse.status'), methodOutputText('subagents.list')].some(Boolean) ? 'Integration output loaded' : 'Integration output not loaded';
    case 'evidence': return [methodOutputText('runs.list'), methodOutputText('trace.list'), methodOutputText('verify.run')].some(Boolean) ? 'Evidence output loaded' : 'Evidence output not loaded';
    case 'system': return state.systemPrompt ? 'System prompt loaded' : 'System prompt not loaded';
    case 'settings': return `Workspace ${state.settings.workspace || 'default'} · binary ${state.settings.vegvisirBinary || 'auto'}`;
  }
}

function renderChat(): string {
  const hiddenMessageCount = Math.max(0, state.messages.length - CHAT_RENDER_MESSAGE_LIMIT);
  const visibleMessages = hiddenMessageCount ? state.messages.slice(-CHAT_RENDER_MESSAGE_LIMIT) : state.messages;
  const transcriptPrefix = hiddenMessageCount
    ? `<div class="vv-soft-panel mx-auto max-w-4xl p-3 text-center text-xs text-vv-muted">Showing latest ${visibleMessages.length} of ${state.messages.length} messages to keep Desktop responsive.</div>`
    : '';
  const transcript = visibleMessages.length || state.pendingAssistant
    ? `${transcriptPrefix}${visibleMessages.map(renderMessage).join('')}${state.pendingAssistant ? renderPendingAssistantMessage() : ''}`
    : renderEmptyTranscript();
  return `
    <div class="chat-panel">
      <div id="chat-scroll-surface" tabindex="0" role="region" aria-label="Conversation history" class="vv-scrollbar min-h-0 overflow-y-auto overflow-x-hidden px-5 py-5">
        <div class="mx-auto max-w-4xl space-y-5 pb-4">
          ${transcript}
          ${renderModelWorkingIndicator()}
        </div>
      </div>
      <div id="chat-composer-surface">
        ${canvasMode ? '' : renderFailedOutboxRecovery()}
        ${renderComposer()}
      </div>
    </div>
  `;
}

function renderPendingAssistantMessage(): string {
  return `<div id="pending-assistant-message">${renderMessage({ role: 'assistant', content: state.pendingAssistant })}</div>`;
}

function renderEmptyTranscript(): string {
  return `<div class="welcome">
    <div class="landscape" aria-hidden="true">${landscape}</div>
    <h2>What are we working on?</h2>
    <div class="starters">${starters.map(([glyph, title, prompt], index) =>
      `<button data-starter="${index}" title="${escapeHtml(prompt)}">${icon(glyph)}${title}${icon('diagonal')}</button>`).join('')}</div>
  </div>`;
}

function renderComposer(): string {
  const paused = isApprovalPaused();
  const bypass = startupDangerousBypassRequested() || runtimeDangerousBypassEnabled();
  const model = state.session?.model || state.settings.model || 'Default model';
  const provider = state.session?.provider || state.settings.provider;
  return `<div class="compose">
    <div class="editor">
      <textarea id="turn-input" rows="2" aria-label="Message Vegvisir" placeholder="${paused ? 'Review the pending approval to continue.' : 'Ask Vegvisir to do something, or type / for commands…'}" ${paused ? 'disabled' : ''}>${escapeHtml(state.chatDraft)}</textarea>
      <div class="controls">
        <button data-panel="providers" title="Select provider, model or agent">${icon('providers')}<span>${escapeHtml(provider ? provider + ' / ' + model : model)}</span>${icon('down')}</button>
        <button data-panel="commands" title="Slash commands" aria-label="Slash commands">${icon('commands')}</button>
        <button data-panel="runtime" class="${bypass ? 'text-vv-red' : ''}">${icon('approvals')}${bypass ? 'Bypass' : 'Policy gated'}</button>
        ${paused ? '<button data-panel="approvals" class="text-vv-amber">Review</button>' : ''}
        <button id="send-turn" title="Send message" aria-label="Send message" ${canSendChatTurn() ? '' : 'disabled'}>${icon('up')}</button>
      </div>
    </div>
    <div class="tips">${!state.bridgeRunning ? 'Start the bridge to send your draft' : paused ? 'Approval required' : 'Enter to send · Shift + Enter for a new line'}
      <button data-panel="sessions">${icon('sessions')}Load session</button>
    </div>
  </div>`;
}

function renderFailedOutboxRecovery(): string {
  if (!state.failedOutbox.length) return '';
  return `
    <div class="chat-recovery vv-scrollbar rounded-xl border border-vv-amber/45 bg-vv-amber/10 p-2 text-xs text-vv-amber">
      <div class="mb-2 font-black">Recovered unsent Desktop message${state.failedOutbox.length === 1 ? '' : 's'}</div>
      <div class="space-y-2">
        ${state.failedOutbox.map((item) => `
          <div class="flex flex-wrap items-start justify-between gap-2 rounded-lg border border-vv-amber/25 bg-vv-inset/16 p-2">
            <div class="min-w-0 flex-1">
              <div class="truncate font-mono text-[0.68rem] text-vv-amber/80">${escapeHtml(item.kind)} · ${escapeHtml(formatTimestamp(new Date(item.createdAt).toISOString()))}</div>
              <div class="mt-1 line-clamp-2 break-words text-vv-text">${escapeHtml(item.content)}</div>
              <div class="mt-1 truncate text-vv-muted">${escapeHtml(item.error)}</div>
            </div>
            <div class="flex shrink-0 gap-1">
              <button class="vv-action px-2 py-1 text-[0.65rem]" data-failed-turn-restore="${escapeHtml(item.id)}">Restore</button>
              <button class="vv-action px-2 py-1 text-[0.65rem]" data-failed-turn-dismiss="${escapeHtml(item.id)}">Dismiss</button>
            </div>
          </div>`).join('')}
      </div>
    </div>`;
}

function renderSessions(): string {
  const sessions = Array.isArray(state.sessions) ? state.sessions : [];
  return `
    <div class="space-y-4">
      <section class="vv-panel p-4">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h2 class="text-base font-black">Session loader</h2>
            <p class="mt-2 text-xs leading-5 text-vv-muted">Load saved Vegvisir sessions for the active workspace without leaving the desktop UI. This uses the same harness session store and <code class="text-vv-cyan">/load</code> path as the TUI.</p>
          </div>
          <button id="refresh-sessions" class="vv-action" ${state.bridgeRunning ? '' : 'disabled'}>Refresh sessions</button>
        </div>
        <div class="mt-3 rounded-xl border border-vv-line bg-vv-inset/18 p-3 text-xs text-vv-muted">Workspace: <span class="font-mono text-vv-text">${escapeHtml(state.sessionListWorkspace || state.session?.workspace || state.settings.workspace || 'current')}</span></div>
      </section>
      <section class="grid gap-3">
        ${sessions.length ? sessions.map(renderSessionCard).join('') : '<div class="vv-panel p-4 text-sm text-vv-muted">No saved sessions loaded for this workspace. Click refresh or type <code class="text-vv-cyan">/sessions</code> in chat.</div>'}
      </section>
    </div>`;
}

function renderSessionCard(session: any): string {
  const id = String(session.session_id ?? session.id ?? '');
  const title = String(session.title ?? 'untitled');
  const current = Boolean(session.current);
  const messages = Number(session.message_count ?? 0);
  const created = formatTimestamp(session.created_at);
  return `
    <article class="vv-soft-panel p-4 ${current ? 'border-vv-cyan/45 bg-vv-cyan/5' : ''}">
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div class="min-w-0">
          <div class="flex flex-wrap items-center gap-2">
            <h3 class="truncate text-sm font-black text-vv-text">${escapeHtml(title)}</h3>
            ${current ? '<span class="vv-pill text-vv-cyan">Current</span>' : ''}
          </div>
          <div class="mt-2 flex flex-wrap gap-2 text-xs text-vv-muted">
            <span class="vv-pill">${messages} messages</span>
            <span class="vv-pill">${escapeHtml(session.provider ?? 'provider')}</span>
            <span class="vv-pill">${escapeHtml(session.model ?? 'model')}</span>
            <span class="vv-pill">${escapeHtml(created)}</span>
          </div>
          <pre class="vv-code mt-3 truncate text-vv-dim">${escapeHtml(id)}</pre>
        </div>
        <button class="vv-action vv-action-primary" data-session-load="${escapeHtml(id)}" ${state.bridgeRunning && !state.busy && !current ? '' : 'disabled'}>${current ? 'Loaded' : 'Load'}</button>
      </div>
    </article>`;
}

function formatTimestamp(value: unknown): string {
  if (typeof value !== 'string' || !value.trim()) return 'unknown time';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString();
}

function renderWork(): string {
  const visibleEvents = state.events.slice(-WORK_RENDER_EVENT_LIMIT).reverse();
  const hiddenCount = Math.max(0, state.events.length - visibleEvents.length);
  const prefix = hiddenCount
    ? `<div class="vv-soft-panel p-3 text-xs text-vv-muted">Showing latest ${visibleEvents.length} of ${state.events.length} bridge events. Older events are retained but not rendered.</div>`
    : '';
  return `<div class="space-y-3">${prefix}${visibleEvents.map((event) => `
    <article class="vv-soft-panel p-3 opacity-80">
      <div class="mb-2 flex items-center gap-2 font-mono text-[0.68rem] uppercase tracking-[0.2em] text-vv-muted"><span class="h-2 w-2 rounded-full bg-vv-cyan"></span>${escapeHtml(event.type)}</div>
      <pre class="vv-code whitespace-pre-wrap break-words rounded-xl bg-vv-inset/18 p-3">${escapeHtml(JSON.stringify(bridgeEventDisplayPayload(event), null, 2))}</pre>
    </article>
  `).join('') || '<p class="text-vv-muted">No bridge events yet.</p>'}</div>`;
}

function renderApprovals(): string {
  const last = state.approvalFeedback;
  const lastResult = last && last.status !== 'pending'
    ? `<div class="vv-panel mb-4 p-4 text-sm ${last.status === 'success' ? 'border-vv-green/45 text-vv-green' : last.status === 'error' ? 'border-vv-red/45 text-vv-red' : 'border-vv-amber/45 text-vv-amber'}">
        <div class="font-black">Last approval result</div>
        <p class="mt-2 leading-6">${escapeHtml(last.message)}</p>
      </div>`
    : '';
  if (!state.approvals.length) return `${lastResult}<div class="vv-panel p-4 text-sm text-vv-muted">No pending approvals. ${last?.status === 'success' ? 'Last approval executed successfully.' : 'The beast is behaving.'}</div>`;
  return `${lastResult}<div class="grid gap-4">${state.approvals.map(renderApprovalCard).join('')}</div>`;
}

function renderApprovalCard(approval: any): string {
  const id = String(approval.id ?? '');
  const feedback = id ? state.approvalActions[id] : undefined;
  const busy = feedback?.status === 'pending';
  const statusLine = feedback
    ? `<div class="mt-3 rounded-xl border border-vv-cyan/35 bg-vv-cyan/10 px-3 py-2 text-xs text-vv-cyan"><span class="inline-block h-2 w-2 rounded-full bg-vv-cyan ${busy ? 'animate-pulse' : ''}"></span> ${escapeHtml(feedback.message)}</div>`
    : '';
  return `
    <article class="rounded-[1.05rem] border border-vv-red/45 bg-vv-red/10 p-4 shadow-danger">
      <h3 class="text-base font-black text-vv-red">${escapeHtml(approval.tool_name ?? approval.toolName ?? 'approval')}</h3>
      <p class="mt-2 text-sm text-vv-red/75">${escapeHtml(approval.reason ?? approval.risk_label ?? 'Risky action requires approval.')}</p>
      <pre class="vv-code mt-3 whitespace-pre-wrap rounded-xl bg-vv-inset/20 p-3">${escapeHtml(JSON.stringify(approval.args ?? {}, null, 2))}</pre>
      ${statusLine}
      <div class="mt-3 flex flex-wrap gap-2">
        <button class="vv-action" data-approval="${escapeHtml(id)}" data-method="approvals.approveOnceAndExecute" ${busy ? 'disabled' : ''}>${busy ? 'Working…' : 'Approve once'}</button>
        <button class="vv-action" data-approval="${escapeHtml(id)}" data-method="approvals.approveSessionAndExecute" ${busy ? 'disabled' : ''}>Approve session</button>
        <button class="vv-action vv-action-danger" data-approval="${escapeHtml(id)}" data-method="approvals.deny" ${busy ? 'disabled' : ''}>Deny</button>
      </div>
    </article>`;
}

function renderTools(): string {
  return `<div class="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">${state.tools.map((tool) => `
    <article class="vv-panel p-4"><div class="mb-2 flex items-center justify-between gap-2"><h3 class="font-black">${escapeHtml(tool.name)}</h3><small class="vv-pill ${tool.risky ? 'text-vv-amber' : 'text-vv-green'}">${tool.risky ? 'risky' : 'standard'}</small></div><p class="text-xs leading-5 text-vv-muted">${escapeHtml(tool.description ?? '')}</p></article>
  `).join('') || '<p class="text-vv-muted">Tool inventory not loaded.</p>'}</div>`;
}

function renderProviders(): string {
  const providers = Array.isArray(state.providers) ? state.providers : [];
  const models = Array.isArray(state.models) ? state.models : [];
  const agents = Array.isArray(state.agents) ? state.agents : [];
  return `
    <div class="space-y-4">
      <div class="vv-panel p-4">
        <h2 class="mb-2 text-base font-black">Provider / model control</h2>
        <p class="mb-3 text-xs leading-5 text-vv-muted">Selections are sent through Vegvisir bridge methods. The desktop app never calls OpenAI directly and never handles plaintext provider secrets.</p>
        <div class="grid gap-3 lg:grid-cols-3">
          <section>${renderSelectorCards('Providers', providers, 'provider')}</section>
          <section>${renderSelectorCards('Models', models, 'model')}</section>
          <section>${renderSelectorCards('Agents', agents, 'agent')}</section>
        </div>
      </div>
      <div class="grid gap-4 lg:grid-cols-2">
        <section><h2 class="mb-3 text-base font-black">Provider JSON</h2>${renderPre(JSON.stringify(state.providers, null, 2))}</section>
        <section><h2 class="mb-3 text-base font-black">Model / agent JSON</h2>${renderPre(JSON.stringify({ models: state.models, agents: state.agents }, null, 2))}</section>
      </div>
    </div>`;
}

function renderSelectorCards(title: string, items: any[], kind: 'provider' | 'model' | 'agent'): string {
  const currentProvider = state.session?.provider ?? state.session?.current_provider;
  const currentModel = state.session?.model ?? state.session?.current_model;
  const activeAgent = state.session?.agent ?? state.session?.active_agent;
  const cards = items.map((item) => {
    const id = String(item.name ?? item.id ?? item.model ?? item.provider ?? 'unknown');
    const label = String(item.display_name ?? item.displayName ?? item.name ?? item.id ?? id);
    const meta = kind === 'model'
      ? `${item.provider ?? item.modelProvider ?? ''}${item.contextWindow || item.context_window ? ` · ${item.contextWindow ?? item.context_window} ctx` : ''}`
      : kind === 'provider'
        ? `${item.kind ?? ''}${item.auth_type ? ` · ${item.auth_type}` : ''}`
        : `${item.mode ?? item.description ?? ''}`;
    const active = (kind === 'provider' && id === currentProvider) || (kind === 'model' && id === currentModel) || (kind === 'agent' && id === activeAgent);
    return `
      <button class="vv-soft-panel w-full p-3 text-left ${active ? 'border-vv-cyan bg-vv-cyan/10' : ''}" data-select-${kind}="${escapeHtml(id)}">
        <div class="flex items-center justify-between gap-2"><span class="truncate font-black">${escapeHtml(label)}</span>${active ? '<span class="vv-pill text-vv-cyan">active</span>' : ''}</div>
        <div class="mt-1 truncate text-xs text-vv-muted">${escapeHtml(meta)}</div>
      </button>`;
  }).join('');
  return `<h3 class="mb-2 font-black">${escapeHtml(title)}</h3><div class="space-y-2">${cards || '<p class="text-xs text-vv-muted">Not loaded.</p>'}</div>`;
}


function renderCapabilities(): string {
  const capabilities = state.capabilities ?? {};
  const nativeMethods = Array.isArray(capabilities.native_methods) ? capabilities.native_methods : [];
  const commandBacked = Array.isArray(capabilities.command_backed_methods) ? capabilities.command_backed_methods : [];
  const commandCount = Array.isArray(capabilities.commands) ? capabilities.commands.length : state.commands.length;
  return `
    <div class="space-y-4">
      <section class="vv-panel p-4">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h2 class="text-base font-black">Bridge parity map</h2>
            <p class="mt-2 max-w-3xl text-xs leading-5 text-vv-muted">The desktop app consumes Vegvisir through <code class="text-vv-cyan">vegvisir app-server</code>. Native methods carry typed UI data; command-backed methods provide named parity endpoints for the full harness command families.</p>
          </div>
          <button class="vv-action" data-bridge-method="bridge.capabilities" ${bridgeMethodDisabledAttr('bridge.capabilities')}>Refresh capabilities</button>
        </div>
        <div class="mt-4 grid gap-3 md:grid-cols-3">
          ${metricCard('Native methods', nativeMethods.length, 'typed bridge surface')}
          ${metricCard('Command-backed methods', commandBacked.length, 'slash-command parity')}
          ${metricCard('Slash commands', commandCount, 'registered TUI surface')}
        </div>
      </section>
      <div class="grid gap-4 lg:grid-cols-2">
        <section class="vv-panel p-4">
          <h3 class="mb-3 font-black">Native methods</h3>
          <div class="flex flex-wrap gap-2">${nativeMethods.map((method: string) => `<span class="vv-pill">${escapeHtml(method)}</span>`).join('') || '<span class="text-xs text-vv-muted">Not loaded.</span>'}</div>
        </section>
        <section class="vv-panel p-4">
          <h3 class="mb-3 font-black">Command-backed parity methods</h3>
          <div class="vv-scrollbar max-h-[38rem] space-y-2 overflow-auto pr-1">${commandBacked.map(renderBridgeMethodRow).join('') || '<p class="text-xs text-vv-muted">Not loaded.</p>'}</div>
        </section>
      </div>
      <section><h3 class="mb-2 font-black">Raw capability payload</h3>${renderPre(JSON.stringify(capabilities, null, 2))}</section>
    </div>`;
}

function metricCard(label: string, value: number | string, hint: string): string {
  return `<div class="vv-soft-panel p-4"><div class="text-2xl font-black text-vv-cyan">${escapeHtml(String(value))}</div><div class="mt-1 text-sm font-bold">${escapeHtml(label)}</div><div class="mt-1 text-xs text-vv-muted">${escapeHtml(hint)}</div></div>`;
}

function renderBridgeMethodRow(spec: any): string {
  const method = String(spec.method ?? '');
  const command = String(spec.command ?? '');
  const subcommand = spec.default_subcommand ? ` ${spec.default_subcommand}` : '';
  return `<button class="vv-soft-panel w-full p-3 text-left hover:border-vv-line2" data-bridge-method="${escapeHtml(method)}" ${bridgeMethodDisabledAttr(method)}>
    <div class="font-mono text-xs font-black text-vv-cyan">${escapeHtml(method)}</div>
    <div class="mt-1 text-xs text-vv-muted">${escapeHtml(command + subcommand)}</div>
  </button>`;
}

function renderMemoryWorkbench(): string {
  const actions = [
    ['memory.status', 'Status', 'Active CMS-v2 user/project scope'],
    ['memory.recent', 'Recent', 'Recent project-scoped memories'],
    ['memory.usedThisTurn', 'Used this turn', 'Latest context artifact'],
    ['memory.writesThisSession', 'Writes this session', 'Memory writeback audit'],
    ['memory.context', 'Prepare context', 'ECM context for a message'],
    ['memory.recall', 'Recall', 'Retrieve CMS memories by query'],
    ['memory.searchChatGpt', 'Search ChatGPT archive', 'Explicit imported archive search'],
    ['memory.export', 'Export', 'Export memories through Vegvisir'],
  ];
  return renderMethodWorkbench('Memory / CMS / ECM', 'Memory operations remain owned by CMS-v2 and Vegvisir. The desktop app only sends structured bridge requests and displays returned evidence.', actions, 'memory.status', state.memory || methodOutputText('memory.status'));
}

function renderSkillsWorkbench(): string {
  const actions = [
    ['skills.status', 'Status', 'Skill registry and bundle status'],
    ['skills.compile', 'Compile', 'Compile local source/help into skill draft'],
    ['skills.route', 'Route', 'Route a task to matching skills'],
    ['skills.load', 'Load', 'Load skill body/context'],
    ['skills.eval', 'Eval', 'Run deterministic skill evals'],
    ['skills.forge', 'Forge', 'Prepare/refine skill bundle'],
    ['skills.patch', 'Patch', 'Patch curated skills'],
    ['skills.curate', 'Curate', 'Curate registry candidates'],
    ['skills.detect', 'Detect', 'Detect skill opportunities'],
    ['skills.trace', 'Trace', 'Inspect skill routing traces'],
    ['skills.promote', 'Promote', 'Promote bundle to registry'],
    ['skills.archive', 'Archive', 'Archive bundle'],
  ];
  return renderMethodWorkbench('Skills / Skiller / LSL', 'These entry points expose the skill system without reimplementing Skiller in the GUI.', actions, 'skills.status', methodOutputText('skills.status'));
}

function renderIntegrationsWorkbench(): string {
  const actions = [
    ['mcp.status', 'MCP status', 'Configured MCP servers'],
    ['mcp.tools', 'MCP tools', 'Available MCP tools'],
    ['mcp.authMap', 'Auth map', 'MCP/HBSE auth mapping'],
    ['mcp.reload', 'Reload MCP', 'Reload configured servers'],
    ['hbse.status', 'HBSE status', 'Secret-ref broker state'],
    ['hbse.services', 'HBSE services', 'Service-ref registry'],
    ['hbse.usageThisSession', 'HBSE session usage', 'Secret-ref usage audit'],
    ['subagents.list', 'Subagents', 'Durable worker board'],
    ['subagents.config', 'Subagent config', 'Default provider/model/limit for child agents'],
    ['subagents.timeline', 'Timeline', 'Subagent lifecycle events'],
    ['subagents.policy', 'Policy', 'Subagent concurrency policy'],
    ['agents.templates', 'Agent templates', 'Reusable agent templates'],
    ['agents.show', 'Agent show', 'Inspect active/specified agent'],
  ];
  return renderMethodWorkbench('Integrations', 'MCP, HBSE, agents, and subagents stay behind Vegvisir policy. Do not paste plaintext secrets into any field.', actions, 'mcp.status', [methodOutputText('mcp.status'), methodOutputText('hbse.status'), methodOutputText('subagents.list')].filter(Boolean).join('\n\n'));
}

function renderEvidenceWorkbench(): string {
  const actions = [
    ['verify.run', 'Verify', 'Run readiness checks'],
    ['eval.run', 'Eval', 'Run deterministic eval suite'],
    ['trace.list', 'Trace', 'Recent harness trace events'],
    ['work.list', 'Work log', 'Tool/activity timeline'],
    ['runs.list', 'Runs', 'Run artifact bundles'],
    ['runs.show', 'Show run', 'Inspect latest/specified run'],
    ['runs.diff', 'Run diff', 'Captured run diff'],
    ['runs.replayPlan', 'Replay plan', 'Manual replay checklist'],
  ];
  return renderMethodWorkbench('Evidence / verification', 'Use these controls before trusting or packaging changes. Outputs are generated by Vegvisir commands and artifacts.', actions, 'runs.list', [methodOutputText('runs.list'), methodOutputText('trace.list'), methodOutputText('verify.run')].filter(Boolean).join('\n\n'));
}

function renderMethodWorkbench(title: string, description: string, actions: string[][], primaryMethod: string, output: string): string {
  const selected = state.selectedBridgeMethod || primaryMethod;
  const selectedOutput = methodOutputText(selected);
  return `
    <div class="space-y-4">
      <section class="vv-panel p-4">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h2 class="text-base font-black">${escapeHtml(title)}</h2>
            <p class="mt-2 max-w-3xl text-xs leading-5 text-vv-muted">${escapeHtml(description)}</p>
          </div>
          <button class="vv-action" data-bridge-method="${escapeHtml(primaryMethod)}" ${bridgeMethodDisabledAttr(primaryMethod)}>Refresh</button>
        </div>
        ${renderBridgeMethodParameterForm(selected)}
        <div class="mt-4 grid gap-2 md:grid-cols-2 xl:grid-cols-3">
          ${actions.map(([method, label, hint]) => `<button class="vv-soft-panel p-3 text-left hover:border-vv-line2 ${selected === method ? 'border-vv-cyan bg-vv-cyan/10' : ''}" data-bridge-method="${escapeHtml(method)}" ${bridgeMethodDisabledAttr(method)}>
            <div class="font-black">${escapeHtml(label)}</div>
            <div class="mt-1 font-mono text-[0.68rem] text-vv-cyan">${escapeHtml(method)}</div>
            <div class="mt-1 text-xs text-vv-muted">${escapeHtml(hint)}</div>
          </button>`).join('')}
        </div>
      </section>
      <section><h3 class="mb-2 font-black">Latest output${selected ? ` · ${escapeHtml(selected)}` : ''}</h3>${renderPre(selectedOutput || output || 'No output loaded yet. Run an action above.')}</section>
    </div>`;
}

function renderBridgeMethodParameterForm(selectedMethod: string): string {
  const draft = state.bridgeDraft;
  return `
    <div class="mt-4 rounded-2xl border border-vv-line bg-vv-inset/16 p-3">
      <div class="mb-2 flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 class="text-sm font-black">Parameterized method call</h3>
          <p class="mt-1 text-xs text-vv-muted">Use raw for exact slash-command arguments, or fill common fields used by recall, runs, agents, subagents, skills, and memory methods.</p>
        </div>
        <button class="vv-action vv-action-primary" data-run-selected-bridge-method="${escapeHtml(selectedMethod)}" ${bridgeMethodDisabledAttr(selectedMethod)}>Run selected</button>
      </div>
      <div class="grid gap-2 md:grid-cols-2 xl:grid-cols-4">
        ${bridgeDraftField('raw', 'Raw args', draft.raw, 'e.g. recent --global')}
        ${bridgeDraftField('query', 'Query', draft.query, 'search or context query')}
        ${bridgeDraftField('id', 'ID', draft.id, 'run/task/memory id')}
        ${bridgeDraftField('name', 'Name', draft.name, 'agent/project/title')}
        ${bridgeDraftField('path', 'Path', draft.path, 'file or bundle path')}
        ${bridgeDraftField('value', 'Value', draft.value, 'setting/new value')}
        ${bridgeDraftField('target', 'Target', draft.target, 'verify/eval target')}
        ${bridgeDraftField('scope', 'Scope', draft.scope, 'all/runtime/global')}
        ${bridgeDraftField('limit', 'Limit', draft.limit, 'numeric limit')}
        <label class="flex items-center gap-2 rounded-xl border border-vv-line bg-vv-inset/20 px-3 py-2 text-xs text-vv-muted"><input type="checkbox" data-bridge-param="global" ${draft.global ? 'checked' : ''} /> Global</label>
      </div>
    </div>`;
}

function bridgeDraftField(name: keyof Omit<BridgeMethodDraft, 'global'>, label: string, value: string, placeholder: string): string {
  return `<label class="grid gap-1"><span class="text-[0.68rem] text-vv-muted">${escapeHtml(label)}</span><input class="vv-focus rounded-xl border border-vv-line bg-vv-inset/20 px-3 py-2 text-xs text-vv-text placeholder:text-vv-dim" data-bridge-param="${escapeHtml(name)}" value="${escapeHtml(value)}" placeholder="${escapeHtml(placeholder)}" /></label>`;
}

function methodOutputText(method: string): string {
  const payload = state.methodOutputs[method];
  if (!payload) return '';
  return payload.output ?? JSON.stringify(payload, null, 2);
}

function renderCommands(): string {
  const commands = Array.isArray(state.commands) ? state.commands : [];
  const groups = commandGroups(commands);
  return `
    <div class="space-y-4">
      <div class="vv-panel p-4">
        <h2 class="text-base font-black">Full Vegvisir command surface</h2>
        <p class="mt-2 text-xs leading-5 text-vv-muted">Every registered Vegvisir slash command is discoverable here and can be invoked through <code class="text-vv-cyan">command.invoke</code>. Structured app panels are convenience wrappers, not a separate runtime.</p>
        <div class="mt-3 flex gap-2">
          <input id="command-palette-input" class="vv-focus min-w-0 flex-1 rounded-xl border border-vv-line bg-vv-inset/20 px-3 py-2 text-xs text-vv-text placeholder:text-vv-dim" placeholder="/subagents list, /mcp status, /skills status, /verify runtime..." />
          <button id="run-palette-command" class="vv-action">Invoke</button>
        </div>
      </div>
      ${Object.entries(groups).map(([group, items]) => `
        <section class="vv-panel p-4">
          <h3 class="mb-3 text-sm font-black uppercase tracking-[0.18em] text-vv-muted">${escapeHtml(group)}</h3>
          <div class="grid gap-2 md:grid-cols-2 xl:grid-cols-3">
            ${(items as any[]).map(renderCommandCard).join('')}
          </div>
        </section>`).join('')}
    </div>`;
}

function commandGroups(commands: any[]): Record<string, any[]> {
  const groups: Record<string, any[]> = {
    Sessions: [], Runtime: [], Providers: [], Memory: [], Skills: [], Integrations: [], Evidence: [], Other: [],
  };
  for (const command of commands) {
    const name = String(command.name ?? '');
    const bucket = ['/new','/sessions','/load','/workspace','/projects','/save','/branch','/fork','/title'].includes(name) ? 'Sessions'
      : ['/tools','/tool-limit','/approvals','/auto','/autonomy','/cancel','/turn-repair','/recover','/status'].includes(name) ? 'Runtime'
      : ['/models','/model','/provider','/providers','/auth','/effort','/fast','/model-request'].includes(name) ? 'Providers'
      : ['/memory','/recall','/remember','/context','/summary','/handoff'].includes(name) ? 'Memory'
      : ['/skills'].includes(name) ? 'Skills'
      : ['/mcp','/hbse','/subagents','/agent','/agents','/speech','/tts','/config','/profile','/ka'].includes(name) ? 'Integrations'
      : ['/diff','/runs','/verify','/eval','/trace','/work','/history','/system','/system-prompt'].includes(name) ? 'Evidence'
      : 'Other';
    groups[bucket].push(command);
  }
  return Object.fromEntries(Object.entries(groups).filter(([, items]) => items.length));
}

function renderCommandCard(command: any): string {
  const name = String(command.name ?? '');
  return `
    <article class="vv-soft-panel p-3">
      <div class="flex items-center justify-between gap-2"><h4 class="font-mono text-sm font-black text-vv-cyan">${escapeHtml(name)}</h4><button class="vv-action px-2 py-1 text-[0.65rem]" data-command-run="${escapeHtml(name)}">Run</button></div>
      <p class="mt-2 text-xs leading-5 text-vv-muted">${escapeHtml(command.description ?? '')}</p>
      <pre class="vv-code mt-2 truncate text-[0.68rem] text-vv-dim">${escapeHtml(command.usage ?? name)}</pre>
    </article>`;
}

function renderRuntime(): string {
  const runtime = state.runtimeStatus ?? {};
  return `
    <div class="space-y-4">
      <section class="vv-panel p-4">
        <h2 class="mb-2 text-base font-black">Harness runtime and policy</h2>
        <p class="mb-3 text-xs leading-5 text-vv-muted">These controls call structured bridge methods or Vegvisir slash commands; approvals, command allow-lists, HBSE, CMS, USRL, and dangerous-bypass policy remain enforced by the harness.</p>
        <div class="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
          <button class="vv-action" data-fast="true">Fast on</button>
          <button class="vv-action" data-fast="false">Fast off</button>
          <select id="effort-select" class="vv-focus rounded-xl border border-vv-line bg-vv-inset/30 px-3 py-2 text-sm text-vv-text">
            <option value="default">effort: default</option><option value="minimal">minimal</option><option value="low">low</option><option value="medium">medium</option><option value="high">high</option>
          </select>
          <div class="flex gap-2"><input id="tool-limit-input" class="vv-focus min-w-0 rounded-xl border border-vv-line bg-vv-inset/30 px-3 py-2 text-sm text-vv-text" placeholder="tool rounds/default" /><button id="set-tool-limit" class="vv-action">Set</button></div>
        </div>
      </section>
      <div class="grid gap-4 lg:grid-cols-2"><section><h3 class="mb-2 font-black">Status</h3>${renderPre(JSON.stringify(runtime.session ?? state.session ?? {}, null, 2))}</section><section><h3 class="mb-2 font-black">Policy output</h3>${renderPre(`${runtime.status_output ?? ''}

${runtime.tools_output ?? ''}`.trim() || 'No runtime status loaded.')}</section></div>
    </div>`;
}

function renderOpenAiBridge(): string {
  const info = state.openaiCompat ?? {};
  const hbse = state.hbseOnboarding ?? {};
  return `
    <div class="space-y-4">
      <section class="vv-panel p-4">
        <h2 class="text-base font-black">OpenAI-compatible Vegvisir bridge</h2>
        <p class="mt-2 text-xs leading-5 text-vv-muted">Use this only to point OpenAI-compatible clients at Vegvisir. Provider access still flows through Vegvisir/HBSE; the desktop app does not request or expose API keys.</p>
        <div class="mt-3 grid gap-3 md:grid-cols-2">
          <div><div class="text-xs text-vv-muted">Base URL</div><pre class="vv-code vv-panel mt-1 p-3">${escapeHtml(info.base_url ?? 'Not loaded')}</pre></div>
          <div><div class="text-xs text-vv-muted">Launch command</div><pre class="vv-code vv-panel mt-1 p-3 whitespace-pre-wrap">${escapeHtml(info.launch_command ?? 'Not loaded')}</pre></div>
        </div>
      </section>
      <div class="grid gap-4 lg:grid-cols-2">
        <section><h3 class="mb-2 font-black">OpenAI compat metadata</h3>${renderPre(JSON.stringify(info, null, 2))}</section>
        <section><h3 class="mb-2 font-black">HBSE onboarding metadata</h3>${renderPre(JSON.stringify(hbse, null, 2))}</section>
      </div>
    </div>`;
}


function renderExplorer(): string {
  const explorer = state.fileExplorer;
  const currentWorkspace = String(state.session?.workspace ?? state.settings.workspace ?? '').trim();
  const selectedEntry = explorer.entries.find((entry) => entry.path === explorer.selectedPath);
  const selectedDirectory = selectedEntry?.isDir ? selectedEntry.path : explorer.selectedPath;
  const workspacePath = selectedDirectory || explorer.path || currentWorkspace;
  return `
    <div class="grid h-full grid-cols-1 grid-rows-[auto_minmax(10rem,1fr)] gap-3">
      <section class="vv-panel p-3">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="min-w-0 flex-1">
            <h2 class="text-base font-black">Workspace Explorer</h2>
            <p class="mt-1 text-xs leading-5 text-vv-muted">Browse local directories and switch the Vegvisir bridge workspace with the mouse.</p>
            <div class="mt-2 flex flex-wrap items-center gap-2 text-xs text-vv-muted">
              <span class="vv-pill">active: ${escapeHtml(currentWorkspace || 'default/home')}</span>
              <span class="vv-pill text-vv-cyan ${explorer.loading ? '' : 'hidden'}" data-explorer-loading-badge><span class="vv-mini-spinner" aria-hidden="true"></span> loading</span>
            </div>
          </div>
          <div class="flex flex-wrap gap-2">
            <button class="vv-action" id="explorer-home" ${explorer.home ? '' : 'disabled'}>Home</button>
            <button class="vv-action" id="explorer-current-workspace" ${currentWorkspace ? '' : 'disabled'}>Current workspace</button>
            <button class="vv-action" id="explorer-up" ${explorer.parent ? '' : 'disabled'}>Up</button>
            <button class="vv-action" id="explorer-refresh">Refresh</button>
          </div>
        </div>
        <div class="mt-3 flex gap-2">
          <input id="explorer-path-input" class="vv-focus min-w-0 flex-1 rounded-xl border border-vv-line bg-vv-inset/20 px-3 py-2 font-mono text-xs text-vv-text placeholder:text-vv-dim" value="${escapeHtml(explorer.path || currentWorkspace)}" placeholder="Directory path" />
          <button class="vv-action" id="explorer-go">Go</button>
          <button class="vv-action vv-action-primary" data-explorer-switch-workspace="${escapeHtml(workspacePath)}" ${workspacePath ? '' : 'disabled'}>${state.bridgeRunning ? 'Switch + restart' : 'Set workspace'}</button>
        </div>
        ${explorer.error ? `<pre class="vv-code mt-3 whitespace-pre-wrap rounded-xl border border-vv-red/45 bg-vv-red/10 p-3 text-vv-red">${escapeHtml(explorer.error)}</pre>` : ''}
        ${renderExplorerBreadcrumbs(explorer.path)}
      </section>
      <section class="vv-panel grid min-h-0 grid-cols-1 grid-rows-[auto_minmax(0,1fr)] overflow-hidden p-0">
        <div class="grid grid-cols-[minmax(0,1fr)_auto_auto_auto] gap-2 border-b border-vv-line bg-vv-inset/20 px-3 py-2 font-mono text-[0.68rem] uppercase tracking-[0.18em] text-vv-muted">
          <span>Name</span><span>Size</span><span>Modified</span><span>Action</span>
        </div>
        <div class="vv-scrollbar min-h-0 overflow-auto" data-explorer-list tabindex="0" aria-label="Directory entries">
          ${renderExplorerEntries()}
        </div>
      </section>
    </div>`;
}

function updateExplorerDom(): boolean {
  const roots = document.querySelectorAll<HTMLElement>('[data-panel-root="explorer"]');
  if (!roots.length) return false;
  const explorerHtml = renderExplorer();
  roots.forEach((root) => { root.innerHTML = explorerHtml; });
  return true;
}

function renderExplorerEntries(): string {
  const explorer = state.fileExplorer;
  if (!explorer.entries.length) {
    return `<div class="p-4 text-sm text-vv-muted">${explorer.loading ? 'Loading directory…' : 'No entries loaded. Click Home, Current workspace, Go, or Refresh.'}</div>`;
  }
  const visibleLimit = Math.max(1, explorer.visibleLimit || EXPLORER_INITIAL_VISIBLE_ENTRIES);
  const visibleEntries = explorer.entries.slice(0, visibleLimit);
  const hiddenCount = Math.max(0, explorer.entries.length - visibleEntries.length);
  const backendTruncated = explorer.truncated
    ? `<div class="border-b border-vv-line/60 bg-vv-amber/10 px-3 py-2 text-xs text-vv-amber">Showing first ${explorer.entries.length.toLocaleString()} entries returned by the native browser limit. Narrow the path if this directory is larger.</div>`
    : '';
  const showMore = hiddenCount > 0
    ? `<button class="w-full border-b border-vv-line/60 px-3 py-3 text-left text-xs font-semibold text-vv-cyan hover:bg-vv-text/[0.035]" data-explorer-show-more="1">Show ${Math.min(EXPLORER_VISIBLE_INCREMENT, hiddenCount).toLocaleString()} more entries (${hiddenCount.toLocaleString()} hidden)</button>`
    : '';
  return `${backendTruncated}${visibleEntries.map(renderExplorerEntry).join('')}${showMore}`;
}

function renderExplorerBreadcrumbs(path: string): string {
  if (!path) return '';
  const parts = path.split('/').filter(Boolean);
  const rootButton = `<button class="vv-action px-2 py-1 text-[0.68rem]" data-explorer-open="/">/</button>`;
  let cursor = '';
  const buttons = parts.map((part) => {
    cursor += `/${part}`;
    return `<button class="vv-action px-2 py-1 text-[0.68rem]" data-explorer-open="${escapeHtml(cursor)}">${escapeHtml(part)}</button>`;
  });
  return `<div class="vv-scrollbar mt-3 flex items-center gap-1 overflow-x-auto pb-1">${[rootButton, ...buttons].join('<span class="text-vv-dim">›</span>')}</div>`;
}

function renderExplorerEntry(entry: FileExplorerEntry): string {
  const selected = state.fileExplorer.selectedPath === entry.path;
  const icon = entry.isDir ? (entry.gitRepo ? '⌬' : '▸') : '·';
  const typeLabel = entry.isDir ? (entry.gitRepo ? 'git workspace' : 'directory') : entry.isSymlink ? 'symlink' : 'file';
  return `
    <div class="grid grid-cols-[minmax(0,1fr)_auto_auto_auto] items-center gap-2 border-b border-vv-line/60 px-3 py-2 text-sm ${selected ? 'bg-vv-cyan/10' : 'hover:bg-vv-text/[0.035]'}">
      <button class="min-w-0 text-left" data-explorer-select="${escapeHtml(entry.path)}" ${entry.isDir ? `data-explorer-open="${escapeHtml(entry.path)}"` : ''}>
        <div class="flex min-w-0 items-center gap-2">
          <span class="grid h-6 w-6 shrink-0 place-items-center rounded-lg border border-vv-line bg-vv-text/[0.035] text-vv-cyan">${icon}</span>
          <span class="truncate font-semibold text-vv-text">${escapeHtml(entry.name)}</span>
          <span class="vv-pill shrink-0 ${entry.gitRepo ? 'text-vv-green' : ''}">${escapeHtml(typeLabel)}</span>
        </div>
        <div class="mt-1 truncate font-mono text-[0.68rem] text-vv-dim">${escapeHtml(entry.path)}</div>
      </button>
      <span class="font-mono text-xs text-vv-muted">${escapeHtml(formatFileSize(entry.size))}</span>
      <span class="font-mono text-xs text-vv-muted">${escapeHtml(formatModifiedTime(entry.modifiedMs))}</span>
      <div class="flex justify-end gap-1">
        ${entry.isDir ? `<button class="vv-action px-2 py-1 text-[0.65rem]" data-explorer-open="${escapeHtml(entry.path)}">Open</button><button class="vv-action vv-action-primary px-2 py-1 text-[0.65rem]" data-explorer-switch-workspace="${escapeHtml(entry.path)}">Workspace</button>` : ''}
      </div>
    </div>`;
}

function formatFileSize(value: unknown): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—';
  if (value < 1024) return `${value} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let size = value / 1024;
  let index = 0;
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024;
    index += 1;
  }
  return `${size.toFixed(size >= 10 ? 1 : 2)} ${units[index]}`;
}

function formatModifiedTime(value: unknown): string {
  const numeric = typeof value === 'string' ? Number(value) : value;
  if (typeof numeric !== 'number' || !Number.isFinite(numeric)) return '—';
  const date = new Date(numeric);
  if (Number.isNaN(date.getTime())) return '—';
  return date.toLocaleDateString();
}

async function loadExplorerDirectory(path?: string): Promise<void> {
  const token = state.fileExplorer.requestToken + 1;
  const startedAt = performance.now();
  state.fileExplorer = {
    ...state.fileExplorer,
    loading: true,
    error: '',
    requestToken: token,
  };
  updateExplorerLoadingIndicator();
  try {
    const listing = await invoke<FileExplorerListing>('fs_list_directory', { path: path || null });
    if (state.fileExplorer.requestToken !== token) return;
    state.fileExplorer = {
      path: listing.path,
      parent: listing.parent ?? '',
      home: listing.home ?? '',
      entries: Array.isArray(listing.entries) ? listing.entries : [],
      loading: false,
      error: '',
      selectedPath: listing.path,
      visibleLimit: EXPLORER_INITIAL_VISIBLE_ENTRIES,
      truncated: Boolean(listing.truncated),
      totalEntries: Number(listing.totalEntries ?? listing.entries?.length ?? 0),
      requestToken: token,
    };
    recordDesktopPerf('explorer_directory_loaded', {
      elapsedMs: Math.round(performance.now() - startedAt),
      entries: state.fileExplorer.entries.length,
      truncated: state.fileExplorer.truncated,
    });
  } catch (error) {
    if (state.fileExplorer.requestToken !== token) return;
    state.fileExplorer = {
      ...state.fileExplorer,
      loading: false,
      error: String(error),
      requestToken: token,
    };
  }
  if (!updateExplorerDom()) requestRender();
}

function updateExplorerLoadingIndicator(): void {
  const explorerRoots = document.querySelectorAll('[data-panel-root="explorer"]');
  if (!explorerRoots.length) {
    render();
    return;
  }
  explorerRoots.forEach((explorerRoot) => {
    const badge = explorerRoot.querySelector<HTMLElement>('[data-explorer-loading-badge]');
    if (badge) badge.classList.remove('hidden');
  });
}

async function switchWorkspace(path: string): Promise<void> {
  const workspace = path.trim();
  if (!workspace) return;
  state.settings.workspace = workspace;
  saveSettings();
  state.fileExplorer.selectedPath = workspace;
  state.activePanel = 'explorer';
  state.events.push({ type: 'desktop.workspace.selected', payload: { workspace } });
  if (state.bridgeRunning) {
    await restartBridge();
  } else {
    render();
  }
}

function renderSystem(): string {
  return `<div><button id="refresh-system" class="vv-action mb-3">Refresh system prompt</button>${renderPre(state.systemPrompt || 'No system prompt loaded.')}</div>`;
}

function renderSettings(): string {
  return `
    ${renderAppearance()}
    <form class="vv-panel grid max-w-3xl gap-3 p-4" id="settings-form">
      <h2 class="text-base font-bold">Bridge settings</h2>
      ${field('vegvisirBinary', 'Vegvisir binary', state.settings.vegvisirBinary ?? '')}
      ${field('workspace', 'Workspace', state.settings.workspace ?? '')}
      ${field('provider', 'Provider', state.settings.provider ?? '')}
      ${field('model', 'Model', state.settings.model ?? '')}
      ${field('agent', 'Agent', state.settings.agent ?? '')}
      <label class="flex items-center gap-3 text-sm text-vv-muted"><input type="checkbox" name="autoStart" ${state.settings.autoStart === false ? '' : 'checked'} /> Auto-start bridge when the desktop app opens</label>
      <label class="flex items-center gap-3 text-sm text-vv-muted"><input type="checkbox" name="dangerousBypass" ${startupDangerousBypassRequested() ? 'checked' : ''} /> Dangerous bypass at startup</label>
      <p class="text-xs leading-5 text-vv-muted">Leave Vegvisir binary blank for automatic resolution. Desktop checks <code class="text-vv-cyan">VEGVISIR_BINARY</code>, installed <code class="text-vv-cyan">vegvisir</code>/<code class="text-vv-cyan">vegvisir-rust</code>, packaged resource paths, and source-checkout <code class="text-vv-cyan">target/debug/vegvisir-rust</code>. Packaged AppImages may not inherit your shell PATH; if bridge start fails, set an absolute path such as <code class="text-vv-cyan">/usr/local/bin/vegvisir</code>.</p>
      <p class="text-xs leading-5 text-vv-muted">Desktop does not bypass Vegvisir. It spawns <code class="text-vv-cyan">vegvisir app-server</code> so providers, HBSE, CMS, tools, approvals, and policy remain owned by the harness.</p>
      <div class="flex flex-wrap gap-2"><button class="vv-action vv-action-primary w-fit" type="submit">Save settings</button><button class="vv-action w-fit" type="button" data-module-add="explorer">Open Explorer</button></div>
    </form>
  `;
}

function field(name: string, label: string, value: string): string {
  return `<label class="grid gap-1.5"><span class="text-xs text-vv-muted">${escapeHtml(label)}</span><input class="vv-focus rounded-xl border border-vv-line bg-vv-inset/20 px-3 py-2 text-sm text-vv-text" name="${name}" value="${escapeHtml(value)}" /></label>`;
}

function renderPre(value: string): string {
  return `<pre class="vv-code vv-panel vv-scrollbar max-h-[72vh] overflow-auto whitespace-pre-wrap break-words p-4">${escapeHtml(value)}</pre>`;
}

function activeTitle(): string {
  const label = panels.find((panel) => panel.id === state.activePanel)?.label ?? 'Workbench';
  if (state.activePanel === 'chat') return isApprovalPaused() ? 'Vegvisir is paused for approval' : state.busy ? 'Vegvisir is working…' : 'Ask Vegvisir to work';
  return label;
}

function projectName(): string {
  const workspace = state.session?.workspace ?? state.settings.workspace ?? '';
  const trimmed = String(workspace).replace(/\/$/, '');
  if (!trimmed) return 'local';
  return trimmed.split('/').filter(Boolean).pop() ?? trimmed;
}


function addOrFocusModule(panelId: PanelId): void {
  const layout = currentLayout();
  const existing = layout.modules.find((module) => module.panelId === panelId);
  if (existing) {
    focusModule(existing.id);
    return;
  }
  addModule(panelId);
}

function addModule(panelId: PanelId): void {
  const layout = currentLayout();
  const panel = panelDefinition(panelId);
  const offset = layout.modules.length % 10;
  const module: CanvasModuleInstance = {
    id: uniqueId(`module-${panelId}`),
    panelId,
    title: panel.label,
    x: snap(48 + offset * 36),
    y: snap(48 + offset * 32),
    width: panel.defaultWidth,
    height: panel.defaultHeight,
    collapsed: false,
    locked: false,
    z: maxModuleZ(layout) + 1,
  };
  layout.modules.push(module);
  state.activePanel = panelId;
  saveLayouts();
  refreshPanelData(panelId);
  render();
}

function removeModule(instanceId: string): void {
  const layout = currentLayout();
  layout.modules = layout.modules.filter((module) => module.id !== instanceId);
  saveLayouts();
  render();
}

function focusModule(instanceId: string): void {
  const layout = currentLayout();
  const module = layout.modules.find((item) => item.id === instanceId);
  if (!module) return;
  module.z = maxModuleZ(layout) + 1;
  state.activePanel = module.panelId;
  saveLayouts();
  refreshPanelData(module.panelId);
  render();
}

function collapseModule(instanceId: string): void {
  const module = currentLayout().modules.find((item) => item.id === instanceId);
  if (!module) return;
  module.collapsed = !module.collapsed;
  module.z = maxModuleZ() + 1;
  saveLayouts();
  render();
}

function toggleModuleLock(instanceId: string): void {
  const module = currentLayout().modules.find((item) => item.id === instanceId);
  if (!module) return;
  module.locked = !module.locked;
  saveLayouts();
  render();
}

function updateModuleBounds(instanceId: string, x: number, y: number, width: number, height: number): void {
  const module = currentLayout().modules.find((item) => item.id === instanceId);
  if (!module) return;
  const panel = panelDefinition(module.panelId);
  module.x = Math.max(0, snap(x));
  module.y = Math.max(0, snap(y));
  module.width = Math.max(panel.minWidth, snap(width));
  module.height = Math.max(panel.minHeight, snap(height));
}

function createLayoutTab(): void {
  const name = window.prompt('Layout tab name?', 'New Layout')?.trim() || 'New Layout';
  const tab: CanvasLayoutTab = { id: uniqueId('layout'), name, modules: [] };
  state.layout.tabs.push(tab);
  state.layout.activeTabId = tab.id;
  saveLayouts();
  render();
}

function duplicateLayoutTab(): void {
  const layout = currentLayout();
  const name = window.prompt('Duplicate layout as?', `${layout.name} Copy`)?.trim() || `${layout.name} Copy`;
  const tab: CanvasLayoutTab = {
    id: uniqueId('layout'),
    name,
    modules: layout.modules.map((module) => ({ ...module, id: uniqueId(`module-${module.panelId}`), x: module.x + 24, y: module.y + 24 })),
  };
  state.layout.tabs.push(tab);
  state.layout.activeTabId = tab.id;
  saveLayouts();
  render();
}

function renameLayoutTab(): void {
  const layout = currentLayout();
  const name = window.prompt('Rename layout tab?', layout.name)?.trim();
  if (!name) return;
  layout.name = name;
  saveLayouts();
  render();
}

function deleteLayoutTab(): void {
  if (state.layout.tabs.length <= 1) return;
  const layout = currentLayout();
  if (!window.confirm(`Delete layout tab "${layout.name}"?`)) return;
  state.layout.tabs = state.layout.tabs.filter((tab) => tab.id !== layout.id);
  state.layout.activeTabId = state.layout.tabs[0]?.id ?? '';
  saveLayouts();
  render();
}

function switchLayoutTab(tabId: string): void {
  if (!state.layout.tabs.some((tab) => tab.id === tabId)) return;
  state.layout.activeTabId = tabId;
  canvasInteraction = null;
  saveLayouts();
  render();
}

function resetLayoutTab(): void {
  const current = currentLayout();
  if (!window.confirm(`Reset layout tab "${current.name}" to its default module set?`)) return;
  const defaults = defaultLayoutState();
  const replacement = defaults.tabs.find((tab) => tab.id === current.id) ?? createLayoutTabFromPanels(current.id, current.name, []);
  current.modules = replacement.modules.map((module) => ({ ...module, id: uniqueId(`module-${module.panelId}`) }));
  saveLayouts();
  render();
}

function refreshPanelData(panel: PanelId): void {
  if (!state.bridgeRunning || panel === 'explorer') return;
  if (panel === 'tools') requestUpdate('tools.list');
  if (panel === 'approvals') requestUpdate('approvals.list');
  if (panel === 'providers') {
    requestUpdate('providers.list');
    requestUpdate('models.list');
    requestUpdate('agents.list');
  }
  if (panel === 'sessions') requestUpdate('session.list', {}, 'sessions');
  if (panel === 'diff') requestUpdate('diff.current', {}, 'diff');
  if (panel === 'memory') requestUpdate('memory.status', {}, 'memory');
  if (panel === 'system') requestUpdate('system.prompt', {}, 'system');
  if (panel === 'commands') requestUpdate('commands.list', {}, 'commands');
  if (panel === 'capabilities') requestUpdate('bridge.capabilities', {}, 'capabilities');
  if (panel === 'runtime') requestUpdate('runtime.status', {}, 'runtime');
  if (panel === 'openai') requestUpdate('openai.compat.info', {}, 'openai');
  if (panel === 'skills') requestUpdate('skills.status', {}, 'skills');
  if (panel === 'integrations') {
    requestUpdate('mcp.status', {}, 'mcp');
    requestUpdate('hbse.status', {}, 'hbse');
    requestUpdate('subagents.list', {}, 'subagents');
  }
  if (panel === 'evidence') {
    requestUpdate('runs.list', {}, 'runs');
    requestUpdate('trace.list', {}, 'trace');
  }
}

function startCanvasInteraction(event: PointerEvent, id: string, mode: 'move' | 'resize'): void {
  if ((event.target as HTMLElement).closest('button')) return;
  const module = currentLayout().modules.find((item) => item.id === id);
  if (!module || module.locked) return;
  event.preventDefault();
  module.z = maxModuleZ() + 1;
  canvasInteraction = {
    mode,
    id,
    startClientX: event.clientX,
    startClientY: event.clientY,
    startX: module.x,
    startY: module.y,
    startWidth: module.width,
    startHeight: module.height,
  };
  const frame = document.querySelector<HTMLElement>(`[data-module-frame="${cssEscape(module.id)}"]`);
  if (frame) frame.style.zIndex = String(module.z);
}

function updateCanvasInteraction(event: PointerEvent): void {
  const interaction = canvasInteraction;
  if (!interaction) return;
  const module = currentLayout().modules.find((item) => item.id === interaction.id);
  if (!module) return;
  const deltaX = event.clientX - interaction.startClientX;
  const deltaY = event.clientY - interaction.startClientY;
  if (interaction.mode === 'move') {
    updateModuleBounds(interaction.id, interaction.startX + deltaX, interaction.startY + deltaY, module.width, module.height);
  } else {
    updateModuleBounds(interaction.id, module.x, module.y, interaction.startWidth + deltaX, interaction.startHeight + deltaY);
  }
  scheduleCanvasInteractionDomUpdate();
}

function scheduleCanvasInteractionDomUpdate(): void {
  canvasInteractionDirty = true;
  if (canvasInteractionFrame) return;
  canvasInteractionFrame = requestAnimationFrame(() => {
    canvasInteractionFrame = 0;
    if (!canvasInteractionDirty) return;
    canvasInteractionDirty = false;
    const interaction = canvasInteraction;
    if (!interaction) return;
    const module = currentLayout().modules.find((item) => item.id === interaction.id);
    if (module) applyCanvasInteractionDomUpdate(module);
  });
}

function applyCanvasInteractionDomUpdate(module: CanvasModuleInstance): void {
  const frame = document.querySelector<HTMLElement>(`[data-module-frame="${cssEscape(module.id)}"]`);
  if (frame) {
    frame.style.left = `${module.x}px`;
    frame.style.top = `${module.y}px`;
    frame.style.width = `${module.width}px`;
    frame.style.height = `${module.height}px`;
  }
  const canvasContent = document.querySelector<HTMLElement>('#canvas-content');
  if (canvasContent) {
    const bounds = canvasBounds(currentLayout().modules);
    canvasContent.style.width = `${bounds.width}px`;
    canvasContent.style.height = `${bounds.height}px`;
  }
}

function finishCanvasInteraction(): void {
  if (!canvasInteraction) return;
  const interaction = canvasInteraction;
  canvasInteraction = null;
  canvasInteractionDirty = false;
  if (canvasInteractionFrame) {
    cancelAnimationFrame(canvasInteractionFrame);
    canvasInteractionFrame = 0;
  }
  const module = currentLayout().modules.find((item) => item.id === interaction.id);
  if (module) applyCanvasInteractionDomUpdate(module);
  saveLayouts();
}

function handleExplorerClick(event: Event): void {
  const target = event.target as HTMLElement | null;
  const showMore = target?.closest<HTMLElement>('[data-explorer-show-more]');
  if (showMore) {
    event.preventDefault();
    state.fileExplorer.visibleLimit += EXPLORER_VISIBLE_INCREMENT;
    if (!updateExplorerDom()) requestRender();
    return;
  }
  const switchButton = target?.closest<HTMLElement>('[data-explorer-switch-workspace]');
  if (switchButton) {
    event.preventDefault();
    event.stopPropagation();
    void switchWorkspace(switchButton.dataset.explorerSwitchWorkspace ?? '');
    return;
  }
  const openButton = target?.closest<HTMLElement>('[data-explorer-open]');
  if (openButton) {
    event.preventDefault();
    event.stopPropagation();
    void loadExplorerDirectory(openButton.dataset.explorerOpen ?? '');
    return;
  }
  const selectButton = target?.closest<HTMLElement>('[data-explorer-select]');
  if (selectButton) {
    event.preventDefault();
    state.fileExplorer.selectedPath = selectButton.dataset.explorerSelect ?? '';
    render();
  }
}

function handleDelegatedClick(event: MouseEvent): void {
  const target = event.target as HTMLElement | null;
  if (!target) return;

  if (target.closest('#toggle-rail')) {
    hideRail = !hideRail;
    return render();
  }
  if (target.closest('#toggle-canvas')) {
    canvasMode = !canvasMode;
    localStorage.setItem('vegvisir.desktop.view', canvasMode ? 'canvas' : 'focus');
    render();
    visiblePanelIds().forEach(refreshPanelData);
    return;
  }
  const starter = target.closest<HTMLElement>('[data-starter]');
  if (starter) {
    const prompt = starters[Number(starter.dataset.starter)]?.[2];
    const input = app.querySelector<HTMLTextAreaElement>('#turn-input');
    if (prompt && input && !input.disabled) {
      input.setRangeText(prompt, input.selectionStart, input.selectionEnd, 'end');
      saveChatDraft(input.value);
      input.focus();
    }
    return;
  }
  const startStop = target.closest<HTMLElement>('#start-stop');
  if (startStop) {
    event.preventDefault();
    state.bridgeRunning ? void stopBridge() : void startBridge();
    return;
  }

  if (target.closest('#restart-bridge') || target.closest('#restart-bridge-from-error')) {
    event.preventDefault();
    void restartBridge();
    return;
  }

  if (target.closest('#clear-approval-feedback')) {
    event.preventDefault();
    state.approvalFeedback = null;
    render();
    return;
  }


  if (target.closest('#dismiss-error')) {
    event.preventDefault();
    clearError();
    render();
    return;
  }

  const restoreFailedTurnButton = target.closest<HTMLElement>('[data-failed-turn-restore]');
  if (restoreFailedTurnButton) {
    event.preventDefault();
    restoreFailedTurn(restoreFailedTurnButton.dataset.failedTurnRestore ?? '');
    return;
  }

  const dismissFailedTurnButton = target.closest<HTMLElement>('[data-failed-turn-dismiss]');
  if (dismissFailedTurnButton) {
    event.preventDefault();
    dismissFailedTurn(dismissFailedTurnButton.dataset.failedTurnDismiss ?? '');
    return;
  }

  if (target.closest('#refresh-all')) {
    event.preventDefault();
    void refreshEverything();
    return;
  }

  const panelButton = target.closest<HTMLElement>('[data-panel]');
  if (panelButton) {
    event.preventDefault();
    setPanel(panelButton.dataset.panel ?? 'chat');
    return;
  }

  const addModuleButton = target.closest<HTMLElement>('[data-module-add]');
  if (addModuleButton) {
    event.preventDefault();
    const panelId = addModuleButton.dataset.moduleAdd;
    if (isPanelId(panelId)) canvasMode ? addModule(panelId) : setPanel(panelId);
    return;
  }

  const removeModuleButton = target.closest<HTMLElement>('[data-module-remove]');
  if (removeModuleButton) {
    event.preventDefault();
    removeModule(removeModuleButton.dataset.moduleRemove ?? '');
    return;
  }

  const focusModuleButton = target.closest<HTMLElement>('[data-module-focus]');
  if (focusModuleButton) {
    event.preventDefault();
    focusModule(focusModuleButton.dataset.moduleFocus ?? '');
    return;
  }

  const collapseModuleButton = target.closest<HTMLElement>('[data-module-collapse]');
  if (collapseModuleButton) {
    event.preventDefault();
    collapseModule(collapseModuleButton.dataset.moduleCollapse ?? '');
    return;
  }

  const lockModuleButton = target.closest<HTMLElement>('[data-module-lock]');
  if (lockModuleButton) {
    event.preventDefault();
    toggleModuleLock(lockModuleButton.dataset.moduleLock ?? '');
    return;
  }

  const openFullModuleButton = target.closest<HTMLElement>('[data-module-open-full]');
  if (openFullModuleButton) {
    event.preventDefault();
    const panelId = openFullModuleButton.dataset.moduleOpenFull;
    if (isPanelId(panelId)) setPanel(panelId);
    return;
  }

  const layoutTabButton = target.closest<HTMLElement>('[data-layout-tab]');
  if (layoutTabButton) {
    event.preventDefault();
    switchLayoutTab(layoutTabButton.dataset.layoutTab ?? '');
    return;
  }

  if (target.closest('#layout-add-tab')) {
    event.preventDefault();
    createLayoutTab();
    return;
  }
  if (target.closest('#layout-duplicate-tab')) {
    event.preventDefault();
    duplicateLayoutTab();
    return;
  }
  if (target.closest('#layout-rename-tab')) {
    event.preventDefault();
    renameLayoutTab();
    return;
  }
  if (target.closest('#layout-delete-tab')) {
    event.preventDefault();
    deleteLayoutTab();
    return;
  }
  if (target.closest('#layout-reset-tab')) {
    event.preventDefault();
    resetLayoutTab();
    return;
  }
  if (target.closest('#layout-save')) {
    event.preventDefault();
    saveLayouts();
    return;
  }

  if (target.closest('#explorer-home')) {
    event.preventDefault();
    void loadExplorerDirectory(state.fileExplorer.home || undefined);
    return;
  }
  if (target.closest('#explorer-current-workspace')) {
    event.preventDefault();
    void loadExplorerDirectory(String(state.session?.workspace ?? state.settings.workspace ?? ''));
    return;
  }
  if (target.closest('#explorer-up')) {
    event.preventDefault();
    void loadExplorerDirectory(state.fileExplorer.parent);
    return;
  }
  if (target.closest('#explorer-refresh')) {
    event.preventDefault();
    void loadExplorerDirectory(state.fileExplorer.path || state.settings.workspace || undefined);
    return;
  }
  if (target.closest('#explorer-go')) {
    event.preventDefault();
    const input = document.querySelector<HTMLInputElement>('#explorer-path-input');
    void loadExplorerDirectory(input?.value.trim() || undefined);
    return;
  }

  const explorerRoot = target.closest<HTMLElement>('[data-panel-root="explorer"]');
  if (explorerRoot) {
    handleExplorerClick(event);
    if (event.defaultPrevented) return;
  }

  if (target.closest('#send-turn')) {
    event.preventDefault();
    void sendTurn();
    return;
  }

  if (target.closest('#refresh-sessions')) {
    event.preventDefault();
    void refreshSessions();
    return;
  }

  const sessionLoadButton = target.closest<HTMLElement>('[data-session-load]');
  if (sessionLoadButton) {
    event.preventDefault();
    void loadSession(sessionLoadButton.dataset.sessionLoad ?? '');
    return;
  }

  if (target.closest('#refresh-system')) {
    event.preventDefault();
    requestUpdate('system.prompt', {}, 'system');
    return;
  }

  const approvalButton = target.closest<HTMLElement>('[data-approval]');
  if (approvalButton) {
    event.preventDefault();
    void approve(approvalButton.dataset.approval ?? '', approvalButton.dataset.method ?? 'approvals.deny');
    return;
  }

  const providerButton = target.closest<HTMLElement>('[data-select-provider]');
  if (providerButton) {
    event.preventDefault();
    void selectProvider(providerButton.dataset.selectProvider ?? '');
    return;
  }
  const modelButton = target.closest<HTMLElement>('[data-select-model]');
  if (modelButton) {
    event.preventDefault();
    void selectModel(modelButton.dataset.selectModel ?? '');
    return;
  }
  const agentButton = target.closest<HTMLElement>('[data-select-agent]');
  if (agentButton) {
    event.preventDefault();
    void selectAgent(agentButton.dataset.selectAgent ?? '');
    return;
  }

  const commandRunButton = target.closest<HTMLElement>('[data-command-run]');
  if (commandRunButton) {
    event.preventDefault();
    void runCommandValue(commandRunButton.dataset.commandRun ?? '');
    return;
  }

  const bridgeMethodButton = target.closest<HTMLElement>('[data-bridge-method]');
  if (bridgeMethodButton) {
    event.preventDefault();
    void callBridgeMethodFromWorkbench(bridgeMethodButton.dataset.bridgeMethod ?? '');
    return;
  }

  const runSelectedBridgeMethodButton = target.closest<HTMLElement>('[data-run-selected-bridge-method]');
  if (runSelectedBridgeMethodButton) {
    event.preventDefault();
    void callBridgeMethodFromWorkbench(runSelectedBridgeMethodButton.dataset.runSelectedBridgeMethod || state.selectedBridgeMethod || '');
    return;
  }

  if (target.closest('#run-palette-command')) {
    event.preventDefault();
    const input = document.querySelector<HTMLInputElement>('#command-palette-input');
    void runCommandValue(input?.value.trim() ?? '');
    return;
  }

  const fastButton = target.closest<HTMLElement>('[data-fast]');
  if (fastButton) {
    event.preventDefault();
    void setFastMode(fastButton.dataset.fast === 'true');
    return;
  }

  if (target.closest('#set-tool-limit')) {
    event.preventDefault();
    const input = document.querySelector<HTMLInputElement>('#tool-limit-input');
    void setToolLimit(input?.value.trim() || 'default');
  }
}

function handleDelegatedInput(event: Event): void {
  const target = event.target as HTMLElement | null;
  if (!target) return;
  const settings = target.closest<HTMLElement>('#settings-form');
  if (settings) settings.dataset.edited = 'true';
  if (target.matches('#turn-input')) {
    saveChatDraft((target as HTMLTextAreaElement).value);
    return;
  }

  if (target.matches('[data-bridge-param]')) updateBridgeDraftFromForm(event);
}

function handleDelegatedChange(event: Event): void {
  const target = event.target as HTMLElement | null;
  if (!target) return;

  if (target.matches('#layout-snap')) {
    state.layout.snapToGrid = (target as HTMLInputElement).checked;
    saveLayouts();
    render();
    return;
  }

  if (target.matches('#effort-select')) {
    void setEffort((target as HTMLSelectElement).value);
    return;
  }

  if (target.matches('[data-bridge-param]')) updateBridgeDraftFromForm(event);
}

function handleDelegatedKeydown(event: KeyboardEvent): void {
  const target = event.target as HTMLElement | null;
  if (!target) return;

  if (target.matches('#explorer-path-input') && event.key === 'Enter') {
    event.preventDefault();
    void loadExplorerDirectory((target as HTMLInputElement).value.trim() || undefined);
    return;
  }

  if (target.matches('#turn-input') && event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    void sendTurn();
  }
}

function handleDelegatedSubmit(event: SubmitEvent): void {
  const target = event.target as HTMLElement | null;
  if (!target?.matches('#settings-form')) return;
  event.preventDefault();
  delete target.dataset.edited;
  const form = new FormData(target as HTMLFormElement);
  state.settings = {
    vegvisirBinary: String(form.get('vegvisirBinary') ?? '').trim(),
    workspace: String(form.get('workspace') ?? ''),
    provider: String(form.get('provider') ?? ''),
    model: String(form.get('model') ?? ''),
    agent: String(form.get('agent') ?? ''),
    autoStart: form.get('autoStart') === 'on',
    dangerousBypass: form.get('dangerousBypass') === 'on',
    settingsSchemaVersion: SETTINGS_SCHEMA_VERSION,
  };
  saveSettings();
  render();
}

function handleDelegatedPointerDown(event: PointerEvent): void {
  const target = event.target as HTMLElement | null;
  if (!target) return;

  const dragHandle = target.closest<HTMLElement>('[data-module-drag]');
  if (dragHandle) {
    startCanvasInteraction(event, dragHandle.dataset.moduleDrag ?? '', 'move');
    return;
  }

  const resizeHandle = target.closest<HTMLElement>('[data-module-resize]');
  if (resizeHandle) startCanvasInteraction(event, resizeHandle.dataset.moduleResize ?? '', 'resize');
}

function bindEvents(): void {
  app.addEventListener('click', handleDelegatedClick);
  app.addEventListener('input', handleDelegatedInput);
  app.addEventListener('change', handleDelegatedChange);
  app.addEventListener('keydown', handleDelegatedKeydown);
  app.addEventListener('submit', handleDelegatedSubmit);
  app.addEventListener('pointerdown', handleDelegatedPointerDown);
}

function updateBridgeDraftFromForm(event: Event): void {
  const input = event.target as HTMLInputElement | null;
  if (!input) return;
  const key = input.dataset.bridgeParam as keyof BridgeMethodDraft | undefined;
  if (!key) return;
  if (key === 'global') state.bridgeDraft.global = input.checked;
  else state.bridgeDraft[key] = input.value;
}

async function bootstrap(): Promise<void> {
  initAppearance();
  bindEvents();
  render();
  await refreshStatus();
  if (!state.bridgeRunning && state.settings.autoStart !== false) {
    state.autoStartAttempted = true;
    await startBridge();
  } else {
    render();
  }
}

window.addEventListener('pointermove', (event) => updateCanvasInteraction(event));
window.addEventListener('pointerup', () => finishCanvasInteraction());
window.addEventListener('pointercancel', () => finishCanvasInteraction());

void bootstrap();
// Serialize IPC requests even if a native poll is delayed.
async function schedulePoll(): Promise<void> {
  try {
    await pollBridge();
  } finally {
    const delay = !state.bridgeRunning ? BRIDGE_STATUS_REFRESH_MS : state.busy ? 85 : 350;
    window.setTimeout(schedulePoll, delay);
  }
}
window.setTimeout(schedulePoll, 350);

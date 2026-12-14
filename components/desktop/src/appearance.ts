import { invoke } from '@tauri-apps/api/core';
import { escapeHtml } from './html';

type Palette = { name: string; colors: Record<string, string> };
type Scheme = 'desktop' | 'dark' | 'light';
const key = 'vegvisir.desktop.appearance';
const systemDark = matchMedia('(prefers-color-scheme: dark)');
const dark: Palette = { name: 'Vegvisir', colors: {
  background: '#101517', foreground: '#e4ecec', accent: '#92e4cb', dark_background: '#131a1c',
  lighter_background: '#192123', selection: '#203632', red: '#ff7380', green: '#5ee0b5',
  yellow: '#f5ba83', cyan: '#92cef9', magenta: '#c4b5fd',
} };
const light: Palette = { name: 'Daylight', colors: {
  background: '#f8faf9', foreground: '#182f32', accent: '#096854', dark_background: '#eaf0ee',
  lighter_background: '#ffffff', selection: '#d9ede6', red: '#a92740', green: '#116445',
  yellow: '#894510', cyan: '#165b90', magenta: '#77499a',
} };
const choices = { desktop: 'Follow desktop', dark: 'Dark', light: 'Light' };
const saved = localStorage.getItem(key);
let scheme: Scheme = saved === 'light' || saved === 'dark' ? saved : 'desktop';
let desktop: Palette | null = null;

function palette(id: Scheme): Palette {
  if (id === 'desktop') return desktop ?? (systemDark.matches ? dark : light);
  return id === 'light' ? light : dark;
}

function rgb(hex: string): number[] {
  return [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16));
}

function mix(a: number[], b: number[], weight: number): number[] {
  return a.map((v, i) => Math.round(v + (b[i] - v) * weight));
}

function luminance(color: number[]): number {
  const [r, g, b] = color.map(v => v <= 10 ? v / 3294.6 : ((v / 255 + 0.055) / 1.055) ** 2.4);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: number[], b: number[]): number {
  const x = luminance(a), y = luminance(b);
  return (Math.max(x, y) + .05) / (Math.min(x, y) + .05);
}

function applyScheme(): void {
  const { colors } = palette(scheme);
  const bg = rgb(colors.background), fg = rgb(colors.foreground);
  const isDark = luminance(bg) < luminance(fg);
  const fallback = isDark ? dark : light;
  const panel = colors.lighter_background ? rgb(colors.lighter_background) : mix(bg, fg, .06);
  const rail = colors.dark_background ? rgb(colors.dark_background) : mix(bg, fg, .03);
  // Terminal accents are often too faint for small text on a raised panel.
  function readable(color: number[]): number[] {
    for (let step = 0; step < 10; step++) {
      const candidate = mix(color, fg, step / 10);
      if ([bg, rail, panel].every(base => contrast(candidate, base) >= 4.5)) return candidate;
    }
    return fg;
  }
  const tone = (name: string) => readable(rgb(colors[name] ?? fallback.colors[name]));
  const accent = tone('accent');
  const tokens = {
    bg, fg, rail, panel, accent, inset: isDark ? [0, 0, 0] : mix(bg, fg, .18),
    raised: mix(panel, fg, .055), edge: mix(bg, fg, .16), muted: readable(mix(bg, fg, .68)),
    dim: readable(mix(bg, fg, .56)), selection: colors.selection ? rgb(colors.selection) : mix(bg, accent, .13),
    ink: luminance(accent) > .18 ? [9, 20, 24] : [255, 255, 255],
    red: tone('red'), green: tone('green'), amber: tone('yellow'), blue: tone('cyan'), purple: tone('magenta'),
  };
  const root = document.documentElement;
  root.style.colorScheme = isDark ? 'dark' : 'light';
  root.dataset.appearance = scheme;
  for (const [name, channels] of Object.entries(tokens)) {
    root.style.setProperty('--vv-' + name, channels.join(' '));
  }
}

function desktopLabel(): string {
  return desktop?.name ?? (systemDark.matches ? 'System dark' : 'System light');
}

function preview(id: Scheme): string {
  const { background, foreground, accent, lighter_background } = palette(id).colors;
  return `--paper:${background};--type:${foreground};--tint:${accent};--bar:${lighter_background ?? background}`;
}

export function renderAppearance(): string {
  return `<fieldset class="appearance">
    <legend>Appearance</legend>
    <div class="scheme-options">${(Object.keys(choices) as Scheme[]).map(id => `
      <label>
        <input type="radio" name="appearance" value="${id}" ${scheme === id ? 'checked' : ''}>
        <span class="scheme-preview" aria-hidden="true" style="${preview(id)}"><i></i></span>
        <span>${choices[id]}</span>
      </label>`).join('')}
    </div>
    <p>Desktop palette · <strong data-desktop-palette>${escapeHtml(desktopLabel())}</strong> · Changes are saved automatically.</p>
  </fieldset>`;
}

function updateDesktopPreview(): void {
  if (scheme === 'desktop') applyScheme();
  document.querySelectorAll('[data-desktop-palette]').forEach(el => el.textContent = desktopLabel());
  document.querySelectorAll('[name="appearance"][value="desktop"] + .scheme-preview')
    .forEach(el => el.setAttribute('style', preview('desktop')));
}

let refreshing = false;
async function refreshDesktop(): Promise<void> {
  if (refreshing || document.hidden) return;
  refreshing = true;
  try {
    const next = await invoke<Palette | null>('desktop_palette');
    const usable = next && contrast(rgb(next.colors.background), rgb(next.colors.foreground)) >= 4.5 ? next : null;
    if (JSON.stringify(desktop) === JSON.stringify(usable)) return;
    desktop = usable;
    updateDesktopPreview();
  } catch {
    // Web previews can use prefers-color-scheme without a native theme source.
  } finally {
    refreshing = false;
  }
}

export function initAppearance(): void {
  applyScheme();
  void refreshDesktop();
  document.addEventListener('change', event => {
    const input = event.target;
    if (!(input instanceof HTMLInputElement) || input.name !== 'appearance' || !input.checked) return;
    scheme = input.value as Scheme;
    localStorage.setItem(key, scheme);
    applyScheme();
    if (scheme === 'desktop') void refreshDesktop();
  });
  systemDark.addEventListener('change', () => {
    if (!desktop) updateDesktopPreview();
  });
  window.addEventListener('focus', refreshDesktop);
  document.addEventListener('visibilitychange', refreshDesktop);
  window.setInterval(() => {
    if (scheme === 'desktop' || document.querySelector('.appearance')) void refreshDesktop();
  }, 5000);
}

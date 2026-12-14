import {
  Activity, ArrowUp, ArrowUpRight, Blocks, BookOpen, Bot, Box, Braces, Cable, ChevronDown,
  CircleCheck, Command, Compass, Cpu, FileCheck2, Folder, FolderOpen, GitCompareArrows,
  History, LayoutDashboard, MessagesSquare, PanelLeft, Play, Power, RefreshCw, RotateCcw,
  Settings2, ShieldCheck, SlidersHorizontal, Sparkles, Terminal, Wrench, createElement,
} from 'lucide';
import type { PanelId } from './types';
import { panelDefinition } from './panels';
import { escapeHtml } from './html';

const icons = {
  chat: MessagesSquare, sessions: History, explorer: FolderOpen, diff: GitCompareArrows,
  approvals: ShieldCheck, work: Activity, evidence: FileCheck2, tools: Wrench, memory: Box,
  skills: Sparkles, integrations: Blocks, providers: Cpu, commands: Terminal, system: Braces,
  settings: Settings2, openai: Cable, runtime: SlidersHorizontal, capabilities: Bot,
  canvas: LayoutDashboard, sidebar: PanelLeft, refresh: RefreshCw, restart: RotateCcw,
  power: Power, up: ArrowUp, down: ChevronDown, start: Play, folder: Folder, compass: Compass,
  diagonal: ArrowUpRight, check: CircleCheck, book: BookOpen, command: Command,
};

const svg = new Map<string, string>();
export function icon(id: keyof typeof icons): string {
  if (!svg.has(id)) {
    const element = createElement(icons[id]);
    element.setAttribute('aria-hidden', 'true');
    svg.set(id, element.outerHTML);
  }
  return svg.get(id)!;
}

const groups: [string, PanelId[]][] = [
  ['Workspace', ['chat', 'sessions', 'explorer', 'diff', 'work', 'approvals']],
  ['Agent', ['providers', 'memory', 'skills', 'tools', 'commands']],
  ['Operations', ['evidence', 'runtime', 'integrations', 'capabilities', 'openai', 'system']],
];

export function navigation(active: PanelId, count: number): string {
  function link(id: PanelId) {
    const panel = panelDefinition(id);
    return `<button data-panel="${id}" title="${escapeHtml(panel.hint)}" ${active === id ? 'aria-current="page"' : ''}>
      ${icon(id)}${escapeHtml(panel.label)}${id === 'approvals' && count ? `<b>${count}</b>` : ''}
    </button>`;
  }
  return `<aside class="rail">
    <div class="wordmark">${icon('compass')}Vegvisir</div>
    <nav aria-label="Panels" class="vv-scrollbar">${groups.map(([name, ids]) =>
      `<h2>${name}</h2>${ids.map(link).join('')}`).join('')}</nav>
    <div class="preferences">${link('settings')}</div>
  </aside>`;
}

export const starters = [
  ['book', 'Explore project', 'Explain this project’s structure, entry points, and how to run it.'],
  ['diff', 'Review changes', 'Review my working tree for regressions and missing tests.'],
  ['check', 'Run checks', 'Find and run the relevant checks, then summarize any failures.'],
] as const;

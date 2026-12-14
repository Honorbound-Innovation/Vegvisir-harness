import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { preview } from 'vite';
import { spawn } from 'node:child_process';
import { mkdtemp, rm, mkdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { resolve, join } from 'node:path';
import { createInterface } from 'node:readline';

test('desktop panels and chat work with the real demo app-server', async (t) => {
  const temp = await mkdtemp(join(tmpdir(), 'vegvisir-ui-'));
  t.after(() => rm(temp, { recursive: true, force: true }));
  const workspace = join(temp, 'example-project');
  await mkdir(workspace);
  const binary = resolve(process.env.CARGO_TARGET_DIR ?? '../../target', 'debug/vegvisir-rust');
  const child = spawn(binary, ['app-server', '--workspace', workspace, '--provider', 'demo', '--model', 'demo-local'],
    { env: { ...process.env, VEGVISIR_HOME: join(temp, 'home') }, stdio: ['pipe', 'pipe', 'inherit'] });
  t.after(() => child.kill());
  const queue = [];
  createInterface({ input: child.stdout }).on('line', line => queue.push(line));
  const server = await preview({ preview: { port: 0, host: '127.0.0.1' } });
  t.after(() => server.httpServer.close());
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 830 } });
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on('pageerror', err => errors.push(err.message));
  let desktopPalette = { name: 'Test forest', colors: { background: '#080a12', foreground: '#d8e4ef', accent: '#b6ff2e' } };
  // Replace only the Tauri IPC transport. Exercise the shipped web bundle and JSONL protocol.
  await page.exposeFunction('nativeInvoke', (command, args) => {
    switch (command) {
      case 'desktop_palette': return desktopPalette;
      case 'fs_list_directory': return {
        path: workspace, entries: Array.from({ length: 70 }, (_, i) =>
          ({ name: 'file-' + i, path: join(workspace, 'file-' + i), isFile: true })),
      };
      case 'bridge_status': return { running: child.exitCode === null, pid: child.pid };
      case 'bridge_poll': return queue.splice(0);
      case 'bridge_send': child.stdin.write(JSON.stringify(args.request) + '\n'); return;
      default: throw Error(command);
    }
  });
  await page.addInitScript(() => { window.__TAURI_INTERNALS__ = { invoke: window.nativeInvoke }; });
  await page.goto('http://127.0.0.1:' + server.httpServer.address().port);
  await page.getByText('example-project', { exact: true }).first().waitFor();
  if (process.env.VEGVISIR_UI_SCREENSHOT) await page.screenshot({path: process.env.VEGVISIR_UI_SCREENSHOT});
  await page.click('[data-starter="0"]');
  const draft = await page.inputValue('#turn-input');
  assert.match(draft, /structure/);
  await page.setViewportSize({ width: 1040, height: 720 });
  const nav = page.locator('.rail nav');
  assert.ok(await nav.evaluate(el => el.scrollHeight > el.clientHeight));
  await nav.hover();
  await page.mouse.wheel(0, 800);
  await page.waitForFunction(() => document.querySelector('.rail nav').scrollTop > 0);
  const panels = await page.locator('.rail [data-panel]').evaluateAll(nodes => nodes.map(n => n.dataset.panel));
  assert.equal(panels.length, 18);
  for (const id of panels) {
    await page.click('.rail [data-panel="' + id + '"]');
    if (id === 'providers') await page.waitForSelector('[data-select-model="demo-local"]');
    if (id === 'tools') await page.waitForSelector('.page article');
    if (id === 'explorer') {
      await page.click('#explorer-current-workspace');
      const list = page.locator('[data-explorer-list]');
      await list.locator('[data-explorer-show-more]').click();
      const last = list.getByText('file-69', { exact: true });
      await last.scrollIntoViewIfNeeded();
      assert.ok(await last.evaluate(el => el.getBoundingClientRect().bottom <=
        el.closest('section').getBoundingClientRect().bottom));
    }
    if (id === 'chat') continue;
    const panel = page.locator('.page[data-panel-root="' + id + '"]');
    const constraints = await panel.evaluate(el => {
      // Exercise overflow even on empty panels, without changing the session.
      const probe = document.createElement('div');
      probe.style.height = '150vh';
      el.append(probe);
      el.scrollTop = el.scrollHeight;
      const result = {
        panelScrolls: el.scrollTop > 0 && probe.getBoundingClientRect().bottom <= el.getBoundingClientRect().bottom + 1,
        toolbarVisible: document.querySelector('.toolbar').getBoundingClientRect().top === 0,
        footerVisible: document.querySelector('.statusbar').getBoundingClientRect().bottom <= innerHeight,
        settingsVisible: document.querySelector('.preferences').getBoundingClientRect().bottom <= innerHeight,
        windowFits: document.querySelector('#app').scrollHeight <= innerHeight && el.scrollWidth <= el.clientWidth + 1,
      };
      probe.remove();
      return result;
    });
    for (const [constraint, ok] of Object.entries(constraints)) assert.ok(ok, id + ' ' + constraint);
  }
  await page.click('.rail [data-panel="chat"]');
  await page.click('#toggle-canvas');
  await page.waitForSelector('#canvas-surface');
  await page.click('#toggle-canvas');
  assert.equal(await page.inputValue('#turn-input'), draft);
  await page.fill('#turn-input', 'hello bridge\n' + 'Long conversation line.\n'.repeat(68));
  await page.press('#turn-input', 'Enter');
  await page.getByText(/Demo response/).first().waitFor();
  await page.waitForSelector('#send-turn:enabled');
  // Assert layout before interacting. Playwright can otherwise scroll an
  // offscreen editor into view and mask a window that is taller than the app.
  const chat = page.locator('#chat-scroll-surface');
  const checkViewport = async () => {
    const layout = await chat.evaluate(surface => {
      const box = selector => document.querySelector(selector).getBoundingClientRect();
      return {
        scrollable: surface.scrollHeight > surface.clientHeight && surface.clientHeight > 0,
        editorVisible: box('#turn-input').top >= surface.getBoundingClientRect().bottom
          && box('#send-turn').bottom <= box('.statusbar').top && box('.statusbar').bottom <= innerHeight,
        windowFits: document.querySelector('#app').scrollHeight <= innerHeight,
      };
    });
    assert.deepEqual(layout, { scrollable: true, editorVisible: true, windowFits: true });
  };
  await checkViewport();
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.waitForFunction(() => {
    const el = document.querySelector('#chat-scroll-surface');
    return el.scrollHeight - el.clientHeight - el.scrollTop < 2;
  });
  await page.setViewportSize({ width: 1040, height: 720 });
  await page.waitForFunction(() => {
    const el = document.querySelector('#chat-scroll-surface');
    return el.scrollHeight - el.clientHeight - el.scrollTop < 2;
  });
  await chat.hover();
  await page.mouse.wheel(0, -480);
  await page.waitForFunction(() => {
    const el = document.querySelector('#chat-scroll-surface');
    return el.scrollTop > 0 && el.scrollHeight - el.clientHeight - el.scrollTop >= 475;
  });
  const position = await chat.evaluate(el => el.scrollTop);
  await page.click('#toggle-rail');
  assert.equal(await page.locator('.rail').count(), 0);
  await page.waitForFunction(y => Math.abs(document.querySelector('#chat-scroll-surface').scrollTop - y) <= 1, position);
  await checkViewport();
  await page.fill('#turn-input', 'Follow-up from a long chat');
  await page.click('#send-turn');
  await page.getByText('Follow-up from a long chat', { exact: true }).waitFor();
  await page.waitForFunction(() => {
    const el = document.querySelector('#chat-scroll-surface');
    return !document.querySelector('#send-turn').disabled && el.scrollHeight - el.clientHeight - el.scrollTop < 2;
  });
  await checkViewport();
  await page.click('#toggle-rail');
  await page.click('.rail [data-panel="settings"]');
  const choose = value => page.check('input[name="appearance"][value="' + value + '"]');
  const color = () => page.locator('.workspace').evaluate(el => getComputedStyle(el).backgroundColor);
  assert.equal(await color(), 'rgb(8, 10, 18)');
  await choose('light');
  assert.equal(await color(), 'rgb(248, 250, 249)');
  await page.reload();
  await page.waitForSelector('html[data-appearance="light"]');
  await page.click('.rail [data-panel="settings"]');
  assert.ok(await page.isChecked('input[value="light"]'));
  await choose('dark');
  assert.equal(await color(), 'rgb(16, 21, 23)');
  await choose('desktop');
  await page.getByText('Test forest', { exact: true }).waitFor();
  await page.fill('input[name="workspace"]', 'unsaved workspace');
  desktopPalette = { name: 'Test ocean', colors: { ...desktopPalette.colors, background: '#202030' } };
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.getByText('Test ocean', { exact: true }).waitFor();
  assert.equal(await color(), 'rgb(32, 32, 48)');
  assert.equal(await page.inputValue('input[name="workspace"]'), 'unsaved workspace');
  desktopPalette = null;
  await page.emulateMedia({ colorScheme: 'light' });
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.getByText('System light', { exact: true }).waitFor();
  assert.equal(await color(), 'rgb(248, 250, 249)');
  assert.deepEqual(errors, []);
});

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
  // Replace only the Tauri IPC transport. Exercise the shipped web bundle and JSONL protocol.
  await page.exposeFunction('nativeInvoke', (command, args) => {
    switch (command) {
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
  const panels = await page.locator('.rail [data-panel]').evaluateAll(nodes => nodes.map(n => n.dataset.panel));
  assert.equal(panels.length, 18);
  for (const id of panels) {
    await page.click('.rail [data-panel="' + id + '"]');
    if (id === 'providers') await page.waitForSelector('[data-select-model="demo-local"]');
    if (id === 'tools') await page.waitForSelector('.page article');
    if (id !== 'chat') await page.locator('.page[data-panel-root="' + id + '"]').waitFor();
  }
  await page.click('.rail [data-panel="chat"]');
  await page.click('#toggle-canvas');
  await page.waitForSelector('#canvas-surface');
  await page.click('#toggle-canvas');
  assert.equal(await page.inputValue('#turn-input'), draft);
  await page.fill('#turn-input', 'hello bridge');
  await page.press('#turn-input', 'Enter');
  await page.getByText(/Demo response/).first().waitFor();
  await page.setViewportSize({ width: 1040, height: 720 });
  await page.click('#toggle-rail');
  assert.equal(await page.locator('.rail').count(), 0);
  assert.deepEqual(errors, []);
});

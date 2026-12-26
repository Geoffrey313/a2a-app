// Executable browser recipe for the Providers (local specification), Projects
// and Onboarding (workspace setup) views.
//
// It serves the production bundle in apps/desktop/dist, stubs the Tauri IPC
// boundary in the page (so the real React views run with no native shell), and
// drives the actual UI through the approved parcours: for Providers, resolve a
// disposable Markdown fixture, attach it, and trigger the explicit not-found
// error; for Projects, show the seeded list, select a project and relay a
// validated launch into the New Flow entry. Screenshots and assertions run in
// Light and Dark. A final pass shows an existing attachment surfaced on load.
// The stub honours the real IPC command contracts; the binding to the real
// daemon is covered by the native Tauri IPC tests.
//
// Prerequisites: `pnpm run build` (produces dist/) and a Chromium for
// Playwright (`pnpm exec playwright install chromium`).
//
// Output directory: $US006_EVIDENCE_DIR, else apps/desktop/e2e/.evidence.

import { chromium } from '@playwright/test';
import { createServer } from 'node:http';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { dirname, extname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const appRoot = resolve(here, '..');
const distDir = join(appRoot, 'dist');
const outDir = process.env.US006_EVIDENCE_DIR
  ? resolve(process.env.US006_EVIDENCE_DIR)
  : join(here, '.evidence');

if (!existsSync(join(distDir, 'index.html'))) {
  console.error('dist/index.html not found. Run `pnpm run build` first.');
  process.exit(1);
}

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json',
};

// Minimal static server for the built bundle. Root-absolute asset paths need an
// HTTP origin; file:// cannot serve them.
function serve() {
  return new Promise((resolveServer) => {
    const server = createServer(async (req, res) => {
      try {
        const path = decodeURIComponent((req.url ?? '/').split('?')[0]);
        const rel = path === '/' ? 'index.html' : path.replace(/^\/+/, '');
        const file = join(distDir, rel);
        if (!file.startsWith(distDir)) {
          res.statusCode = 403;
          res.end('forbidden');
          return;
        }
        const target = existsSync(file) ? file : join(distDir, 'index.html');
        const body = await readFile(target);
        res.setHeader('content-type', MIME[extname(target)] ?? 'application/octet-stream');
        res.end(body);
      } catch {
        res.statusCode = 500;
        res.end('error');
      }
    });
    server.listen(0, '127.0.0.1', () => resolveServer(server));
  });
}

// Injected before any app code: a fake Tauri runtime answering the IPC commands
// the view issues, from a fixture derived from a real disposable file. It tracks
// the attachment like the daemon would, and a source containing "missing" models
// CA-02. `fixture.preattached` seeds an attachment to show on load.
function tauriStub(fixture) {
  let attached = fixture.preattached
    ? { id: fixture.source, title: fixture.title, source: fixture.source }
    : null;
  let nextId = 0;
  const callbacks = {};
  window.__TAURI_INTERNALS__ = {
    transformCallback(cb) {
      const id = (nextId += 1);
      callbacks[id] = cb;
      return id;
    },
    async invoke(cmd, args = {}) {
      switch (cmd) {
        case 'plugin:event|listen':
          return 0;
        case 'plugin:event|unlisten':
          return null;
        case 'open_session':
          return { session_id: 'preview', protocol_version: 1, state: 'idle', cursor: 0 };
        case 'get_state':
          return { state: 'idle', cursor: 0 };
        case 'events_since':
          return [];
        case 'resolve_spec':
          if (String(args.source).includes('missing')) {
            throw 'spec_not_found: no specification at that path';
          }
          return {
            id: fixture.source,
            title: fixture.title,
            source: fixture.source,
            preview: {
              title: fixture.title,
              excerpt: fixture.excerpt,
              line_count: fixture.line_count,
              byte_len: fixture.byte_len,
              truncated: fixture.truncated,
            },
          };
        case 'attach_spec':
          attached = { id: fixture.source, title: fixture.title, source: args.source };
          return attached;
        case 'get_attached_spec':
          return { attached };
        case 'list_projects':
          return fixture.projects ?? [];
        case 'get_project':
          return (fixture.projects ?? []).find((p) => p.id === args.id) ?? null;
        case 'validate_project':
          return null;
        case 'project_launch_intent': {
          const project = (fixture.projects ?? []).find((p) => p.id === args.id);
          return project
            ? {
                project_id: project.id,
                repository: project.repository,
                base_branch: project.base_branch,
              }
            : null;
        }
        case 'confirm_workspace_folder':
          return { root: args.path };
        case 'select_workspace_target':
          return {
            root: args.path,
            config_path: `${args.path}/.a2a/config.yaml`,
            data_dir: `${args.path}/.a2a/daemon-state`,
            config_exists: false,
          };
        case 'create_workspace':
          return {
            config_path: '/home/you/ws/.a2a/config.yaml',
            data_dir: '/home/you/ws/.a2a/daemon-state',
            project: {
              id: 'first',
              name: args.draft?.first_project?.name ?? 'First Project',
              repository: args.draft?.first_project?.repository ?? '',
              base_branch: args.draft?.first_project?.base_branch ?? 'main',
              scope: { allowed_providers: [] },
              bindings: [],
              worktrees: [],
              created_at_ms: 0,
              updated_at_ms: 0,
            },
          };
        case 'preview_workspace_import':
          return {
            version: 1,
            migration_needed: false,
            preserved_sections: ['workspace'],
            projects_count: 0,
            has_started_flow: false,
            last_cursor: null,
            resume_verified: false,
            data_dir: '/home/you/ws/.a2a/daemon-state',
          };
        case 'import_workspace':
          return {
            from_version: 1,
            to_version: 1,
            migrated: false,
            backup_path: null,
            preserved_keys: ['workspace'],
            config_path: '/home/you/ws/.a2a/config.yaml',
            data_dir: '/home/you/ws/.a2a/daemon-state',
          };
        case 'read_workspace_settings':
          return {
            name: null,
            implementer: null,
            auditor: null,
            spec_provider: null,
            tracker: null,
            execution: null,
          };
        default:
          return null;
      }
    },
  };
}

async function capture(page, name) {
  await mkdir(outDir, { recursive: true });
  const file = join(outDir, name);
  await page.screenshot({ path: file, fullPage: true });
  console.log(`captured ${file}`);
}

async function expectText(locator, needle) {
  await locator.waitFor();
  const text = await locator.innerText();
  if (!text.includes(needle)) {
    throw new Error(`expected "${needle}" in element text, got: ${text}`);
  }
}

async function main() {
  // Disposable Markdown fixture on disk; its content drives the stubbed preview.
  const fixtureDir = await mkdtemp(join(tmpdir(), 'us006-fixture-'));
  const fixturePath = join(fixtureDir, 'example.md');
  const content =
    '# Example Local Specification\n\n' +
    '- Goal: demonstrate the local provider.\n' +
    '- Source: a local Markdown file on disk.\n' +
    '- Preview is bounded to the first lines.\n';
  await writeFile(fixturePath, content, 'utf8');
  const projectName = 'Demo Review Project';
  const fixture = {
    source: fixturePath,
    title: 'Example Local Specification',
    excerpt: content.replace(/\n$/, ''),
    line_count: content.replace(/\n$/, '').split('\n').length,
    byte_len: Buffer.byteLength(content, 'utf8'),
    truncated: false,
    projects: [
      {
        id: 'demo',
        name: projectName,
        repository: '/repos/demo',
        base_branch: 'main',
        scope: { allowed_providers: ['git-local'] },
        bindings: [{ provider_id: 'git-local', kind: 'git' }],
        worktrees: [],
        created_at_ms: 0,
        updated_at_ms: 0,
      },
    ],
  };

  const server = await serve();
  const { port } = server.address();
  const url = `http://127.0.0.1:${port}/`;
  const browser = await chromium.launch();

  try {
    // Main parcours: resolve, attach, error in both themes. A fresh context per
    // scheme sets prefers-color-scheme before the app mounts, so the shell
    // resolves the theme from its first render (it tracks the system scheme).
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      // The shell opens on the Flow view; switch to Providers before driving it.
      await page.getByRole('button', { name: 'Providers' }).click();
      const input = page.getByTestId('spec-source-input');
      await input.waitFor();

      await input.fill(fixture.source);
      await page.getByRole('button', { name: 'Resolve' }).click();
      await expectText(page.getByTestId('spec-preview'), 'Example Local Specification');
      await capture(page, `providers-resolved-${colorScheme}.png`);

      const attach = page.getByRole('button', { name: 'Attach to flow' });
      await attach.click();
      await expectText(page.getByTestId('spec-attached'), 'Example Local Specification');
      await capture(page, `providers-attached-${colorScheme}.png`);

      await input.fill('/specs/missing.md');
      await page.getByRole('button', { name: 'Resolve' }).click();
      await expectText(page.getByTestId('spec-error'), 'spec_not_found');
      await capture(page, `providers-error-${colorScheme}.png`);
      await context.close();
    }

    // Existing attachment surfaced on load, before any user action.
    const seeded = await browser.newContext({
      viewport: { width: 1280, height: 860 },
      colorScheme: 'light',
    });
    await seeded.addInitScript(tauriStub, { ...fixture, preattached: true });
    const seededPage = await seeded.newPage();
    await seededPage.goto(url);
    // Switching to Providers opens the session; the existing attachment then
    // surfaces without any interaction with the source input.
    await seededPage.getByRole('button', { name: 'Providers' }).click();
    await expectText(seededPage.getByTestId('spec-attached'), 'Example Local Specification');
    await capture(seededPage, 'providers-attachment-on-load-light.png');
    await seeded.close();

    // Projects parcours: the seeded list renders, a selected project shows its
    // detail, and "Validate and launch" relays a prepared New Flow entry.
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Projects' }).click();
      await expectText(page.getByRole('heading', { name: 'Projects', level: 1 }), 'Projects');
      await page.getByText(projectName).first().waitFor();
      await capture(page, `projects-list-${colorScheme}.png`);

      await page.getByText(projectName).first().click();
      await expectText(page.getByRole('heading', { name: projectName }), projectName);
      await page.getByRole('button', { name: 'Validate and launch' }).click();
      await expectText(page.getByRole('region', { name: 'New flow entry' }), '/repos/demo');
      await capture(page, `projects-launch-${colorScheme}.png`);
      await context.close();
    }

    // Onboarding parcours: select a folder, walk the five-step create wizard
    // (confirming the local-mode notice), and reach the ready confirmation.
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Setup' }).click();
      await expectText(
        page.getByRole('heading', { name: 'Set up your workspace' }),
        'Set up your workspace',
      );
      await page.getByLabel('Workspace folder (new)').fill('/home/you/ws');
      await page.getByRole('button', { name: 'Select folder' }).click();
      await page.getByLabel('Workspace name').fill('Studio workspace');

      await page.getByRole('button', { name: 'Continue' }).click(); // execution
      await expectText(page.getByText(/cloud account/), 'cloud account');
      await capture(page, `onboarding-local-${colorScheme}.png`);

      await page.getByRole('button', { name: 'Continue' }).click(); // providers
      await page.getByRole('button', { name: 'Continue' }).click(); // project
      await page.getByLabel('Project name').fill('First Project');
      await page.getByLabel('Repository path').fill('/home/you/ws/repo');
      await page.getByRole('button', { name: 'Continue' }).click(); // review

      await page.getByRole('button', { name: 'Create workspace', exact: true }).click();
      await expectText(page.getByText('Workspace ready'), 'Workspace ready');
      await capture(page, `onboarding-ready-${colorScheme}.png`);
      await context.close();
    }

    console.log('recipe ok');
  } finally {
    await browser.close();
    server.close();
    await rm(fixtureDir, { recursive: true, force: true });
  }
}

main().catch((reason) => {
  console.error(reason);
  process.exit(1);
});

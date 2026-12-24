import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';
import type { SkillDetail, SkillSummary, SkillValidation } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { SkillsScreen } from './SkillsScreen';
import { ThemeProvider } from '../theme';

const LOCAL_BODY = '# clean-code-structure\n\nKeep a simple structure.\n';
const REMOTE_BODY = '# remote-skill\n\nA remote skill.\n';

let skills: SkillDetail[];

function summary(skill: SkillDetail): SkillSummary {
  return {
    id: skill.id,
    name: skill.name,
    version: skill.version,
    provenance: skill.provenance,
    description: skill.description,
    content_hash: skill.content_hash,
    engines: skill.engines,
    roles: skill.roles,
    status: skill.status,
  };
}

// Mirror the daemon's import contract closely enough to drive the screen: a
// body must begin with a Markdown heading, and a local skill validates while a
// remote one stays pending.
function importReason(content: string): string | null {
  const first = content.split('\n').find((l) => l.trim() !== '');
  if (!first || !first.trimStart().startsWith('# ')) {
    return 'skill content is malformed: body must start with a level-1 Markdown heading';
  }
  return null;
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  skills = [
    {
      id: 'local',
      name: 'clean-code-structure',
      version: '1.2',
      provenance: { origin: 'local', reference: 'clean-code-structure/SKILL.md' },
      description: 'Maintain a simple, readable project structure.',
      content_hash: 'abc123def456aa',
      engines: [],
      roles: [],
      status: 'pending',
      content: LOCAL_BODY,
    },
    {
      id: 'remote',
      name: 'remote-skill',
      version: '2.0',
      provenance: { origin: 'remote', reference: 'remote-skill/SKILL.md' },
      description: 'A remote skill.',
      content_hash: 'ffffffffffffff',
      engines: [],
      roles: ['auditor'],
      status: 'pending',
      content: REMOTE_BODY,
    },
  ];
  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'list_skills':
        return Promise.resolve(skills.map(summary));
      case 'get_skill': {
        const skill = skills.find((s) => s.id === (args?.id as string));
        return skill
          ? Promise.resolve(skill)
          : Promise.reject(new Error('unknown_skill'));
      }
      case 'import_skill': {
        const input = args?.input as {
          name: string;
          version: string;
          provenance: SkillDetail['provenance'];
          description: string;
          content: string;
        };
        const reason = importReason(input.content);
        if (reason) return Promise.reject(new Error(reason));
        const created: SkillDetail = {
          id: `new-${skills.length}`,
          name: input.name,
          version: input.version,
          provenance: input.provenance,
          description: input.description,
          content_hash: 'newhash000000',
          engines: [],
          roles: [],
          status: 'pending',
          content: input.content,
        };
        skills = [...skills, created];
        return Promise.resolve(summary(created));
      }
      case 'set_skill_roles': {
        const id = args?.id as string;
        const roles = args?.roles as SkillDetail['roles'];
        skills = skills.map((s) => (s.id === id ? { ...s, roles } : s));
        return Promise.resolve(summary(skills.find((s) => s.id === id)!));
      }
      case 'validate_skill': {
        const id = args?.id as string;
        const skill = skills.find((s) => s.id === id)!;
        const result: SkillValidation =
          skill.provenance.origin === 'local'
            ? { status: 'validated', message: 'presence and fingerprint verified' }
            : { status: 'pending', message: 'remote reference not verifiable in this delivery' };
        skills = skills.map((s) => (s.id === id ? { ...s, status: result.status } : s));
        return Promise.resolve(result);
      }
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

function renderScreen() {
  return render(
    <ThemeProvider defaultMode="light">
      <SkillsScreen />
    </ThemeProvider>,
  );
}

function catalog() {
  return screen.getByRole('list', { name: 'Skills catalog' });
}

describe('SkillsScreen', () => {
  it('lists skills and shows provenance and version in the detail', async () => {
    renderScreen();
    await waitFor(() => expect(within(catalog()).getByText('clean-code-structure')).toBeInTheDocument());
    // Version is visible in the catalog row.
    expect(within(catalog()).getByText(/v1\.2/)).toBeInTheDocument();
    // The first skill is selected: its provenance is shown in the inspector
    // once its bounded detail has loaded.
    await waitFor(() =>
      expect(screen.getByText('local · clean-code-structure/SKILL.md')).toBeInTheDocument(),
    );
  });

  // CA-01: an invalid import is rejected with a reason and the dialog stays open.
  it('rejects an invalid import with a reason', async () => {
    const user = userEvent.setup();
    renderScreen();
    await waitFor(() => expect(within(catalog()).getByText('clean-code-structure')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'Import skill' }));
    await user.type(screen.getByLabelText('Name'), 'bad');
    await user.type(screen.getByLabelText('Version'), '1.0');
    await user.type(screen.getByLabelText('Reference'), 'bad/SKILL.md');
    await user.type(screen.getByLabelText('Content (SKILL.md)'), 'no heading here');
    await user.click(screen.getByRole('button', { name: 'Import' }));

    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent(/malformed/i));
    // The dialog and its fields are preserved for a retry.
    expect(screen.getByLabelText('Content (SKILL.md)')).toHaveValue('no heading here');
  });

  it('imports a valid skill and selects it', async () => {
    const user = userEvent.setup();
    renderScreen();
    await waitFor(() => expect(within(catalog()).getByText('clean-code-structure')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'Import skill' }));
    await user.type(screen.getByLabelText('Name'), 'fresh-skill');
    await user.type(screen.getByLabelText('Version'), '1.0');
    await user.type(screen.getByLabelText('Reference'), 'fresh/SKILL.md');
    await user.type(screen.getByLabelText('Content (SKILL.md)'), '# Fresh\n\nBody.');
    await user.click(screen.getByRole('button', { name: 'Import' }));

    await waitFor(() => expect(within(catalog()).getByText('fresh-skill')).toBeInTheDocument());
    expect(h.invoke).toHaveBeenCalledWith(
      'import_skill',
      expect.objectContaining({ input: expect.objectContaining({ name: 'fresh-skill' }) }),
    );
  });

  // CA-02: a validated skill bound to a role is available for that role only.
  it('binds a role and makes the skill available only for that role', async () => {
    const user = userEvent.setup();
    renderScreen();
    await waitFor(() => expect(within(catalog()).getByText('clean-code-structure')).toBeInTheDocument());
    // Wait for the selected skill's detail (inspector) to load.
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());

    // The local skill is selected and unbound: not available for any role yet.
    const available = () => screen.getByText('Available for').nextElementSibling as HTMLElement;
    expect(available()).toHaveTextContent('—');

    // Bind to implementer.
    await user.click(screen.getByRole('checkbox', { name: 'implementer' }));
    await waitFor(() =>
      expect(h.invoke).toHaveBeenCalledWith('set_skill_roles', { id: 'local', roles: ['implementer'] }),
    );

    // Validate the local copy; it becomes validated and available for implementer.
    await user.click(screen.getByRole('button', { name: 'Validate skill' }));
    await waitFor(() => expect(within(available()).getByText('implementer')).toBeInTheDocument());
    // It is not available for a role it is not bound to.
    expect(within(available()).queryByText('auditor')).not.toBeInTheDocument();
  });

  it('has no accessibility violations', async () => {
    const { container } = renderScreen();
    await waitFor(() => expect(within(catalog()).getByText('clean-code-structure')).toBeInTheDocument());
    // Include the loaded inspector in the accessibility scan.
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());
    expect(await axe(container)).toHaveNoViolations();
  });
});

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

  // C009-01: a response that returns after the selection changed must update
  // its own skill, never the newly selected one.
  it('does not apply a late role response to a newly selected skill', async () => {
    const user = userEvent.setup();
    let resolveRoles!: (v: SkillSummary) => void;
    const rolesPromise = new Promise<SkillSummary>((r) => {
      resolveRoles = r;
    });
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_skills':
          return Promise.resolve(skills.map(summary));
        case 'get_skill':
          return Promise.resolve(skills.find((s) => s.id === (args?.id as string)));
        case 'set_skill_roles':
          return rolesPromise; // stays pending until the test resolves it
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    renderScreen();
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());

    // Bind implementer on the local skill; the response is held.
    await user.click(screen.getByRole('checkbox', { name: 'implementer' }));
    // Switch to the remote skill while the local response is in flight.
    await user.click(within(catalog()).getByRole('button', { name: /remote-skill/ }));
    await waitFor(() =>
      expect(screen.getByText('remote · remote-skill/SKILL.md')).toBeInTheDocument(),
    );

    // The late local response arrives: it must not touch the remote inspector.
    resolveRoles({ ...summary(skills[0]), roles: ['implementer'] });
    await waitFor(() => expect(screen.getByRole('checkbox', { name: 'auditor' })).toBeEnabled());
    expect(screen.getByRole('checkbox', { name: 'implementer' })).not.toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'auditor' })).toBeChecked();
  });

  // C009-01 + D2: a late validate response must not mark the newly selected
  // remote skill as validated/available.
  it('does not apply a late validate response to a newly selected skill', async () => {
    const user = userEvent.setup();
    let resolveValidate!: (v: SkillValidation) => void;
    const validatePromise = new Promise<SkillValidation>((r) => {
      resolveValidate = r;
    });
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_skills':
          return Promise.resolve(skills.map(summary));
        case 'get_skill':
          return Promise.resolve(skills.find((s) => s.id === (args?.id as string)));
        case 'validate_skill':
          return validatePromise;
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    renderScreen();
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'Validate skill' }));
    await user.click(within(catalog()).getByRole('button', { name: /remote-skill/ }));
    await waitFor(() =>
      expect(screen.getByText('remote · remote-skill/SKILL.md')).toBeInTheDocument(),
    );

    resolveValidate({ status: 'validated', message: 'presence and fingerprint verified' });
    // The remote skill stays pending and available for no role.
    const available = () => screen.getByText('Available for').nextElementSibling as HTMLElement;
    await waitFor(() => expect(available()).toHaveTextContent('—'));
    expect(within(available()).queryByText('auditor')).not.toBeInTheDocument();
  });

  it('shows a loading inspector without the previous actions while a detail loads', async () => {
    const user = userEvent.setup();
    let resolveRemote!: (v: SkillDetail) => void;
    const remotePromise = new Promise<SkillDetail>((r) => {
      resolveRemote = r;
    });
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_skills':
          return Promise.resolve(skills.map(summary));
        case 'get_skill': {
          const id = args?.id as string;
          if (id === 'remote') return remotePromise;
          return Promise.resolve(skills.find((s) => s.id === id));
        }
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    renderScreen();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Validate skill' })).toBeInTheDocument());

    // Switch to the remote skill; its detail is held loading.
    await user.click(within(catalog()).getByRole('button', { name: /remote-skill/ }));
    await waitFor(() => expect(screen.getByText('Loading skill…')).toBeInTheDocument());
    // The previous skill's actions are gone while loading.
    expect(screen.queryByRole('button', { name: 'Validate skill' })).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox', { name: 'implementer' })).not.toBeInTheDocument();

    resolveRemote(skills[1]);
    await waitFor(() =>
      expect(screen.getByText('remote · remote-skill/SKILL.md')).toBeInTheDocument(),
    );
  });

  // C009-03: a role response carries the status from when it was made; it must
  // not revert a newer catalog status (e.g. a validation that landed meanwhile).
  it('keeps the newer catalog status when a role response lands after validation', async () => {
    const user = userEvent.setup();
    let resolveRoles!: (v: SkillSummary) => void;
    const rolesPromise = new Promise<SkillSummary>((r) => {
      resolveRoles = r;
    });
    let resolveValidate!: (v: SkillValidation) => void;
    const validatePromise = new Promise<SkillValidation>((r) => {
      resolveValidate = r;
    });
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_skills':
          return Promise.resolve(skills.map(summary));
        case 'get_skill':
          return Promise.resolve(skills.find((s) => s.id === (args?.id as string)));
        case 'set_skill_roles':
          return rolesPromise;
        case 'validate_skill':
          return validatePromise;
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    renderScreen();
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());
    const localItem = () => within(catalog()).getByRole('button', { name: /clean-code-structure/ });

    // Assign a role, then validate the same skill; both responses are held.
    await user.click(screen.getByRole('checkbox', { name: 'implementer' }));
    await user.click(screen.getByRole('button', { name: 'Validate skill' }));
    // Validation lands first: the catalog row becomes Validated.
    resolveValidate({ status: 'validated', message: 'presence and fingerprint verified' });
    await waitFor(() => expect(within(localItem()).getByText('Validated')).toBeInTheDocument());
    // The older role response (made while Pending) lands last.
    resolveRoles({ ...summary(skills[0]), roles: ['implementer'], status: 'pending' });
    await waitFor(() => expect(screen.getByRole('checkbox', { name: 'implementer' })).toBeChecked());
    // It must not revert the catalog to Pending.
    expect(within(localItem()).getByText('Validated')).toBeInTheDocument();
    expect(within(localItem()).queryByText('Pending')).not.toBeInTheDocument();
  });

  // C009-04: a failed detail load shows an error, not a perpetual loading state.
  it('shows an error instead of a perpetual loading state when the detail fails', async () => {
    const user = userEvent.setup();
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_skills':
          return Promise.resolve(skills.map(summary));
        case 'get_skill': {
          const id = args?.id as string;
          if (id === 'remote') return Promise.reject(new Error('detail unavailable'));
          return Promise.resolve(skills.find((s) => s.id === id));
        }
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    renderScreen();
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());
    await user.click(within(catalog()).getByRole('button', { name: /remote-skill/ }));
    await waitFor(() => expect(screen.getByText('detail unavailable')).toBeInTheDocument());
    expect(screen.queryByText('Loading skill…')).not.toBeInTheDocument();
  });

  // C009-04: an action error from a previous selection must not appear under the
  // newly selected skill.
  it('does not show an old selection action error under the new selection', async () => {
    const user = userEvent.setup();
    let rejectRoles!: (e: Error) => void;
    const rolesPromise = new Promise<SkillSummary>((_resolve, reject) => {
      rejectRoles = reject;
    });
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_skills':
          return Promise.resolve(skills.map(summary));
        case 'get_skill':
          return Promise.resolve(skills.find((s) => s.id === (args?.id as string)));
        case 'set_skill_roles':
          return rolesPromise;
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    renderScreen();
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());
    await user.click(screen.getByRole('checkbox', { name: 'implementer' }));
    await user.click(within(catalog()).getByRole('button', { name: /remote-skill/ }));
    await waitFor(() =>
      expect(screen.getByText('remote · remote-skill/SKILL.md')).toBeInTheDocument(),
    );

    // The local role request fails after the remote skill is shown.
    rejectRoles(new Error('failed to update roles'));
    await waitFor(() => expect(screen.getByRole('checkbox', { name: 'auditor' })).toBeEnabled());
    expect(screen.queryByText('failed to update roles')).not.toBeInTheDocument();
  });

  it('has no accessibility violations', async () => {
    const { container } = renderScreen();
    await waitFor(() => expect(within(catalog()).getByText('clean-code-structure')).toBeInTheDocument());
    // Include the loaded inspector in the accessibility scan.
    await waitFor(() => expect(screen.getByText('Available for')).toBeInTheDocument());
    expect(await axe(container)).toHaveNoViolations();
  });
});

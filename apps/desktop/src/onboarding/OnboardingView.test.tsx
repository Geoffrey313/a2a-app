import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { describe, expect, it, vi } from 'vitest';
import { renderWithTheme } from '../test/renderWithTheme';
import { OnboardingView } from './OnboardingView';
import type { OnboardingGateway } from './gateway';
import type { CreateOutcome, ImportOutcome, ImportPreview, SelectionInfo } from './types';

function selectionInfo(configExists: boolean): SelectionInfo {
  return {
    root: '/home/you/ws',
    config_path: '/home/you/ws/.a2a/config.yaml',
    data_dir: '/home/you/ws/.a2a/daemon-state',
    config_exists: configExists,
  };
}

function createOutcome(): CreateOutcome {
  return {
    config_path: '/home/you/ws/.a2a/config.yaml',
    data_dir: '/home/you/ws/.a2a/daemon-state',
    project: {
      id: 'p1',
      name: 'First Project',
      repository: '/home/you/ws/repo',
      base_branch: 'main',
      scope: { allowed_providers: [] },
      bindings: [],
      worktrees: [],
      created_at_ms: 0,
      updated_at_ms: 0,
    },
  };
}

function importPreview(): ImportPreview {
  return {
    version: 0,
    migration_needed: true,
    preserved_sections: ['workspace', 'mystuff'],
    projects_count: 2,
    has_started_flow: true,
    last_cursor: 7,
    resume_verified: true,
    data_dir: '/home/you/ws/.a2a/daemon-state',
  };
}

function importOutcome(): ImportOutcome {
  return {
    from_version: 0,
    to_version: 1,
    migrated: true,
    backup_path: '/home/you/ws/.a2a/config.yaml.before-migration-x',
    preserved_keys: ['workspace', 'mystuff'],
    config_path: '/home/you/ws/.a2a/config.yaml',
    data_dir: '/home/you/ws/.a2a/daemon-state',
  };
}

function stubGateway(overrides: Partial<OnboardingGateway> = {}): OnboardingGateway {
  return {
    confirm: vi.fn().mockResolvedValue({ root: '/home/you/ws' }),
    select: vi.fn().mockResolvedValue(selectionInfo(false)),
    preview: vi.fn().mockResolvedValue(importPreview()),
    importWorkspace: vi.fn().mockResolvedValue(importOutcome()),
    create: vi.fn().mockResolvedValue(createOutcome()),
    readSettings: vi.fn().mockResolvedValue({
      name: null,
      implementer: null,
      auditor: null,
      spec_provider: null,
      tracker: null,
      execution: null,
    }),
    ...overrides,
  };
}

describe('OnboardingView', () => {
  it('creates a workspace through the five-step wizard', async () => {
    const user = userEvent.setup();
    const gateway = stubGateway();
    renderWithTheme(<OnboardingView gateway={gateway} />);

    // Step 0: select the folder natively, then name the workspace.
    await user.type(screen.getByLabelText('Workspace folder (new)'), '/home/you/ws');
    await user.click(screen.getByRole('button', { name: 'Select folder' }));
    await waitFor(() =>
      expect(gateway.select).toHaveBeenCalledWith('/home/you/ws', 'create', undefined),
    );
    await user.type(screen.getByLabelText('Workspace name'), 'My Workspace');

    // Walk the wizard to the review step.
    await user.click(screen.getByRole('button', { name: 'Continue' })); // execution
    await user.click(screen.getByRole('button', { name: 'Continue' })); // providers
    await user.click(screen.getByRole('button', { name: 'Continue' })); // project
    await user.type(screen.getByLabelText('Project name'), 'First Project');
    await user.type(screen.getByLabelText('Repository path'), '/home/you/ws/repo');
    await user.click(screen.getByRole('button', { name: 'Continue' })); // review

    await user.click(screen.getByRole('button', { name: 'Create workspace' }));

    await waitFor(() => expect(screen.getByText('Workspace ready')).toBeInTheDocument());
    expect(gateway.create).toHaveBeenCalledWith(
      expect.objectContaining({
        name: 'My Workspace',
        execution: { kind: 'local' },
        first_project: expect.objectContaining({
          name: 'First Project',
          repository: '/home/you/ws/repo',
          base_branch: 'main',
        }),
      }),
    );
    expect(screen.getByText('First Project')).toBeInTheDocument();
    // The confirmation gives the operator the explicit open command.
    expect(screen.getByTestId('open-command')).toHaveTextContent('a2ad');
    expect(screen.getByTestId('open-command')).toHaveTextContent('/home/you/ws/.a2a/config.yaml');
  });

  it('invalidates a confirmed target when the folder field changes', async () => {
    const user = userEvent.setup();
    renderWithTheme(<OnboardingView gateway={stubGateway()} />);

    await user.type(screen.getByLabelText('Workspace folder (new)'), '/home/you/ws');
    await user.click(screen.getByRole('button', { name: 'Select folder' }));
    await user.type(screen.getByLabelText('Workspace name'), 'My Workspace');
    expect(screen.getByRole('button', { name: 'Continue' })).toBeEnabled();

    // Editing the folder after selecting makes the confirmed target stale, so
    // the wizard cannot proceed on a target that is no longer shown.
    await user.type(screen.getByLabelText('Workspace folder (new)'), '-other');
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
    expect(screen.queryByTestId('selection-resolved')).not.toBeInTheDocument();
  });

  it('keeps the wizard from advancing until a folder is selected and named', async () => {
    const user = userEvent.setup();
    renderWithTheme(<OnboardingView gateway={stubGateway()} />);

    // Before any selection, Continue is disabled.
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();

    await user.type(screen.getByLabelText('Workspace folder (new)'), '/home/you/ws');
    await user.click(screen.getByRole('button', { name: 'Select folder' }));
    // A selection alone is not enough; the workspace still needs a name.
    await waitFor(() => expect(screen.getByText('/home/you/ws')).toBeInTheDocument());
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();

    await user.type(screen.getByLabelText('Workspace name'), 'My Workspace');
    expect(screen.getByRole('button', { name: 'Continue' })).toBeEnabled();
  });

  it('refuses to create over an existing configuration', async () => {
    const user = userEvent.setup();
    const gateway = stubGateway({ select: vi.fn().mockResolvedValue(selectionInfo(true)) });
    renderWithTheme(<OnboardingView gateway={gateway} />);

    await user.type(screen.getByLabelText('Workspace folder (new)'), '/home/you/ws');
    await user.click(screen.getByRole('button', { name: 'Select folder' }));
    await user.type(screen.getByLabelText('Workspace name'), 'My Workspace');

    expect(
      screen.getByText(/configuration already exists here/i),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
  });

  it('previews then imports an existing installation', async () => {
    const user = userEvent.setup();
    const gateway = stubGateway({ select: vi.fn().mockResolvedValue(selectionInfo(true)) });
    renderWithTheme(<OnboardingView gateway={gateway} />);

    await user.click(screen.getByRole('button', { name: /Import existing A2A/ }));
    await user.type(screen.getByLabelText('Workspace folder'), '/home/you/ws');
    await user.click(screen.getByRole('button', { name: 'Select folder' }));

    // Selecting an import target previews it read-only.
    await waitFor(() => expect(gateway.preview).toHaveBeenCalled());
    expect(screen.getByText(/version 0 \(migrates on import\)/)).toBeInTheDocument();
    expect(screen.getByText(/resumes at 7/)).toBeInTheDocument();
    // The stored settings are read back on preview, consultable without a
    // mutation (the reopen path).
    await waitFor(() => expect(gateway.readSettings).toHaveBeenCalled());
    expect(screen.getByTestId('stored-settings')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Import workspace' }));
    await waitFor(() => expect(screen.getByText('Workspace ready')).toBeInTheDocument());
    expect(screen.getByText(/migrated 0 → 1/)).toBeInTheDocument();
  });

  it('surfaces a gateway rejection without advancing', async () => {
    const user = userEvent.setup();
    const gateway = stubGateway({
      select: vi.fn().mockRejectedValue({ kind: 'invalid_path', message: 'no such directory' }),
    });
    renderWithTheme(<OnboardingView gateway={gateway} />);

    await user.type(screen.getByLabelText('Workspace folder (new)'), '/nope');
    await user.click(screen.getByRole('button', { name: 'Select folder' }));
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('no such directory'));
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
  });

  it('has no accessibility violations on the initial step', async () => {
    const { container } = renderWithTheme(<OnboardingView gateway={stubGateway()} />);
    expect(await axe(container)).toHaveNoViolations();
  });
});

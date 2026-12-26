import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ProjectsView, type ProjectsViewProps } from './ProjectsView';
import type { LaunchIntent, Project } from './types';

afterEach(() => {
  cleanup();
});

const PROJECT: Project = {
  id: 'p1',
  name: 'Demo',
  repository: '/ws/repo',
  base_branch: 'main',
  scope: { allowed_providers: [] },
  bindings: [],
  worktrees: [],
  created_at_ms: 1,
  updated_at_ms: 1,
};

const INTENT: LaunchIntent = {
  project_id: 'p1',
  repository: '/ws/repo',
  base_branch: 'main',
};

function renderView(overrides: Partial<ProjectsViewProps> = {}) {
  const props: ProjectsViewProps = {
    projects: [PROJECT],
    onCreate: vi.fn().mockResolvedValue(PROJECT),
    onImport: vi.fn().mockResolvedValue(PROJECT),
    onUpdate: vi.fn().mockResolvedValue(PROJECT),
    onValidate: vi.fn().mockResolvedValue(undefined),
    onLaunch: vi.fn().mockResolvedValue(INTENT),
    onAddWorktree: vi.fn().mockResolvedValue(undefined),
    onRemoveWorktree: vi.fn().mockResolvedValue(undefined),
    onDelete: vi.fn().mockResolvedValue(undefined),
    onLaunchIntent: vi.fn(),
    ...overrides,
  };
  return { props, ...render(<ProjectsView {...props} />) };
}

describe('ProjectsView', () => {
  it('lists projects', () => {
    renderView();
    expect(screen.getByText('Demo')).toBeInTheDocument();
    expect(screen.getByText('/ws/repo')).toBeInTheDocument();
  });

  it('creates a project from the dialog', async () => {
    const { props } = renderView();
    fireEvent.click(screen.getByRole('button', { name: 'New project' }));
    const dialog = screen.getByRole('dialog', { name: 'New project' });
    fireEvent.change(within(dialog).getByLabelText('Name'), { target: { value: 'Payments' } });
    fireEvent.change(within(dialog).getByLabelText('Repository path'), {
      target: { value: '/ws/payments' },
    });
    fireEvent.change(within(dialog).getByLabelText('Base branch'), { target: { value: 'main' } });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Create' }));
    await waitFor(() =>
      expect(props.onCreate).toHaveBeenCalledWith({
        name: 'Payments',
        repository: '/ws/payments',
        base_branch: 'main',
        scope: { allowed_providers: [] },
        bindings: [],
      }),
    );
  });

  it('relays a validated launch intent to the New Flow entry', async () => {
    const { props } = renderView();
    fireEvent.click(screen.getByText('Demo'));
    fireEvent.click(await screen.findByRole('button', { name: 'Validate and launch' }));
    await waitFor(() => expect(props.onValidate).toHaveBeenCalledWith('p1'));
    expect(props.onLaunch).toHaveBeenCalledWith('p1');
    await waitFor(() => expect(props.onLaunchIntent).toHaveBeenCalledWith(INTENT));
  });

  it('does not relay a launch when validation fails', async () => {
    const onValidate = vi.fn().mockRejectedValue(new Error('not_a_git_repository'));
    const onLaunch = vi.fn().mockResolvedValue(INTENT);
    const onLaunchIntent = vi.fn();
    renderView({ onValidate, onLaunch, onLaunchIntent });
    fireEvent.click(screen.getByText('Demo'));
    fireEvent.click(await screen.findByRole('button', { name: 'Validate and launch' }));
    await waitFor(() => expect(onValidate).toHaveBeenCalledWith('p1'));
    expect(onLaunch).not.toHaveBeenCalled();
    expect(onLaunchIntent).not.toHaveBeenCalled();
  });

  it('creates a project with configured providers and bindings', async () => {
    const { props } = renderView();
    fireEvent.click(screen.getByRole('button', { name: 'New project' }));
    const dialog = screen.getByRole('dialog', { name: 'New project' });
    fireEvent.change(within(dialog).getByLabelText('Name'), { target: { value: 'Payments' } });
    fireEvent.change(within(dialog).getByLabelText('Repository path'), {
      target: { value: '/ws/payments' },
    });
    fireEvent.change(within(dialog).getByLabelText('Base branch'), { target: { value: 'main' } });

    // Allow a provider, then bind it.
    fireEvent.change(within(dialog).getByLabelText('Provider id'), {
      target: { value: 'git-local' },
    });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Add provider' }));
    fireEvent.click(within(dialog).getByRole('button', { name: 'Add binding' }));
    fireEvent.change(within(dialog).getByLabelText('Binding 1 provider id'), {
      target: { value: 'git-local' },
    });
    fireEvent.change(within(dialog).getByLabelText('Binding 1 kind'), { target: { value: 'git' } });

    fireEvent.click(within(dialog).getByRole('button', { name: 'Create' }));
    await waitFor(() =>
      expect(props.onCreate).toHaveBeenCalledWith({
        name: 'Payments',
        repository: '/ws/payments',
        base_branch: 'main',
        scope: { allowed_providers: ['git-local'] },
        bindings: [{ provider_id: 'git-local', kind: 'git' }],
      }),
    );
  });

  it('edits a project and sends an update patch', async () => {
    const { props } = renderView();
    fireEvent.click(screen.getByText('Demo'));
    fireEvent.click(await screen.findByRole('button', { name: 'Edit project' }));
    const dialog = screen.getByRole('dialog', { name: 'Edit project' });
    fireEvent.change(within(dialog).getByLabelText('Name'), { target: { value: 'Renamed' } });
    fireEvent.change(within(dialog).getByLabelText('Provider id'), {
      target: { value: 'git-local' },
    });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Add provider' }));
    fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() =>
      expect(props.onUpdate).toHaveBeenCalledWith('p1', {
        name: 'Renamed',
        repository: '/ws/repo',
        base_branch: 'main',
        scope: { allowed_providers: ['git-local'] },
        bindings: [],
      }),
    );
  });

  it('keeps the edit dialog open and shows a server refusal for an out-of-scope binding', async () => {
    const onUpdate = vi.fn().mockRejectedValue(new Error('provider_out_of_scope'));
    renderView({ onUpdate, error: 'provider_out_of_scope' });
    fireEvent.click(screen.getByText('Demo'));
    fireEvent.click(await screen.findByRole('button', { name: 'Edit project' }));
    const dialog = screen.getByRole('dialog', { name: 'Edit project' });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Add binding' }));
    fireEvent.change(within(dialog).getByLabelText('Binding 1 provider id'), {
      target: { value: 'tracker-remote' },
    });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(onUpdate).toHaveBeenCalled());
    // The dialog stays open and the refusal is visible.
    expect(screen.getByRole('dialog', { name: 'Edit project' })).toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent('provider_out_of_scope');
  });

  it('locks the repository fields while worktrees are attached', async () => {
    const withWorktree: Project = {
      ...PROJECT,
      worktrees: [
        {
          name: 'w1',
          path: '/ws/worktrees/p1/w1',
          base: 'main',
          owner: { kind: 'flow', id: 'flow-1' },
          status: 'active',
        },
      ],
    };
    renderView({ projects: [withWorktree] });
    fireEvent.click(screen.getByText('Demo'));
    fireEvent.click(await screen.findByRole('button', { name: 'Edit project' }));
    const dialog = screen.getByRole('dialog', { name: 'Edit project' });
    expect(within(dialog).getByLabelText('Repository path')).toBeDisabled();
    expect(within(dialog).getByLabelText('Base branch')).toBeDisabled();
  });

  it('adds a worktree with a flow owner', async () => {
    const { props } = renderView();
    fireEvent.click(screen.getByText('Demo'));
    fireEvent.click(await screen.findByRole('button', { name: 'Add worktree' }));
    const dialog = screen.getByRole('dialog', { name: 'Add worktree' });
    fireEvent.change(within(dialog).getByLabelText('Worktree name'), { target: { value: 'w1' } });
    fireEvent.change(within(dialog).getByLabelText('Owner id'), { target: { value: 'flow-1' } });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Add worktree' }));
    await waitFor(() =>
      expect(props.onAddWorktree).toHaveBeenCalledWith('p1', {
        name: 'w1',
        owner: { kind: 'flow', id: 'flow-1' },
      }),
    );
  });
});

import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FlowEvent } from './api/types';

type FlowListener = (event: { payload: FlowEvent }) => void;

const h = vi.hoisted(() => ({
  invoke: vi.fn(),
  listener: { current: null as FlowListener | null },
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: h.invoke,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: [string, FlowListener]) => {
    h.listener.current = args[1];
    return Promise.resolve(() => {});
  },
}));

import App from './App';

// The shell opens on the Flow view; render it and switch to Providers so the
// local-specification view (and its dedicated session) is mounted.
async function renderProviders() {
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: 'Providers' }));
}

const RESOLVED = {
  id: 'spec-1',
  title: 'Local Spec',
  source: '/tmp/spec.md',
  preview: {
    title: 'Local Spec',
    excerpt: '# Local Spec\n\nFirst body line.',
    line_count: 3,
    byte_len: 32,
    truncated: false,
  },
};

// A default handler for the flow handshake; spec commands are added per test.
function flowOnly(cmd: string) {
  switch (cmd) {
    case 'open_session':
      return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
    case 'get_state':
      return Promise.resolve({ state: 'idle', cursor: 0 });
    case 'events_since':
      return Promise.resolve([]);
    default:
      return Promise.reject(new Error(`unexpected command ${cmd}`));
  }
}

afterEach(() => {
  cleanup();
});

beforeEach(() => {
  h.listener.current = null;
  h.invoke.mockReset();
  h.invoke.mockImplementation(flowOnly);
});

describe('Providers (local specification source)', () => {
  it('resolves a local Markdown path and previews it (CA-01)', async () => {
    h.invoke.mockImplementation((cmd: string) => {
      if (cmd === 'resolve_spec') return Promise.resolve(RESOLVED);
      if (cmd === 'get_attached_spec') return Promise.resolve({ attached: null });
      return flowOnly(cmd);
    });

    await renderProviders();
    const input = await screen.findByTestId('spec-source-input');
    fireEvent.change(input, { target: { value: '/tmp/spec.md' } });
    fireEvent.click(screen.getByRole('button', { name: 'Resolve' }));

    const preview = await screen.findByTestId('spec-preview');
    expect(preview).toHaveTextContent('Local Spec');
    expect(preview).toHaveTextContent('3 lines');
    expect(preview).toHaveTextContent('First body line.');
    expect(h.invoke).toHaveBeenCalledWith('resolve_spec', { source: '/tmp/spec.md' });
  });

  it('shows an explicit error when the path is absent or unreadable (CA-02)', async () => {
    h.invoke.mockImplementation((cmd: string) => {
      if (cmd === 'resolve_spec') return Promise.reject(new Error('spec_not_found: no such file'));
      if (cmd === 'get_attached_spec') return Promise.resolve({ attached: null });
      return flowOnly(cmd);
    });

    await renderProviders();
    const input = await screen.findByTestId('spec-source-input');
    fireEvent.change(input, { target: { value: '/tmp/missing.md' } });
    fireEvent.click(screen.getByRole('button', { name: 'Resolve' }));

    const error = await screen.findByTestId('spec-error');
    expect(error).toHaveTextContent('spec_not_found');
    expect(screen.queryByTestId('spec-preview')).not.toBeInTheDocument();
  });

  it('attaches the resolved spec to the flow and reads it back', async () => {
    const attached = { id: 'spec-1', title: 'Local Spec', source: '/tmp/spec.md' };
    let hasAttached = false;
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'resolve_spec':
          return Promise.resolve(RESOLVED);
        case 'attach_spec':
          hasAttached = true;
          return Promise.resolve(attached);
        case 'get_attached_spec':
          return Promise.resolve({ attached: hasAttached ? attached : null });
        default:
          return flowOnly(cmd);
      }
    });

    await renderProviders();
    const input = await screen.findByTestId('spec-source-input');
    fireEvent.change(input, { target: { value: '/tmp/spec.md' } });
    fireEvent.click(screen.getByRole('button', { name: 'Resolve' }));
    await screen.findByTestId('spec-preview');

    const attach = await screen.findByRole('button', { name: 'Attach to flow' });
    await waitFor(() => expect(attach).toBeEnabled());
    fireEvent.click(attach);

    await waitFor(() => expect(screen.getByTestId('spec-attached')).toHaveTextContent('Local Spec'));
    expect(h.invoke).toHaveBeenCalledWith('attach_spec', {
      sessionId: 's1',
      source: '/tmp/spec.md',
    });
    expect(h.invoke).toHaveBeenCalledWith('get_attached_spec');
  });

  it('surfaces an attachment failure without hiding the panel (C006-02)', async () => {
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'resolve_spec':
          return Promise.resolve(RESOLVED);
        case 'get_attached_spec':
          return Promise.resolve({ attached: null });
        case 'attach_spec':
          return Promise.reject(new Error('spec_not_found: file disappeared'));
        default:
          return flowOnly(cmd);
      }
    });

    await renderProviders();
    const input = await screen.findByTestId('spec-source-input');
    fireEvent.change(input, { target: { value: '/tmp/spec.md' } });
    fireEvent.click(screen.getByRole('button', { name: 'Resolve' }));
    const attach = await screen.findByRole('button', { name: 'Attach to flow' });
    await waitFor(() => expect(attach).toBeEnabled());
    fireEvent.click(attach);

    const attachError = await screen.findByTestId('spec-attach-error');
    expect(attachError).toHaveTextContent('Attachment failed');
    expect(attachError).toHaveTextContent('spec_not_found');
    expect(screen.queryByTestId('spec-attached')).not.toBeInTheDocument();
  });

  it('marks the preview stale and will not attach the previous path (C006-02)', async () => {
    h.invoke.mockImplementation((cmd: string) => {
      if (cmd === 'resolve_spec') return Promise.resolve(RESOLVED);
      if (cmd === 'get_attached_spec') return Promise.resolve({ attached: null });
      return flowOnly(cmd);
    });

    await renderProviders();
    const input = await screen.findByTestId('spec-source-input');
    fireEvent.change(input, { target: { value: '/tmp/spec.md' } });
    fireEvent.click(screen.getByRole('button', { name: 'Resolve' }));
    await screen.findByTestId('spec-preview');

    // Edit the path after resolving: the preview is now stale.
    fireEvent.change(input, { target: { value: '/tmp/other.md' } });
    await screen.findByTestId('spec-stale');
    expect(screen.queryByTestId('spec-preview')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Attach to flow' })).not.toBeInTheDocument();
    expect(h.invoke).not.toHaveBeenCalledWith('attach_spec', expect.anything());
  });

  it('does not let a late initial read overwrite a newer confirmed attachment (C006-02)', async () => {
    const OLD = { id: 'old', title: 'Old Attachment', source: '/tmp/old.md' };
    const NEW = { id: 'new', title: 'New Attachment', source: '/tmp/new.md' };
    const NEW_RESOLVED = {
      ...RESOLVED,
      id: 'new',
      title: 'New Attachment',
      source: '/tmp/new.md',
      preview: { ...RESOLVED.preview, title: 'New Attachment' },
    };
    let getCount = 0;
    let resolveInitial: (view: { attached: typeof OLD }) => void = () => {};
    const initialRead = new Promise<{ attached: typeof OLD }>((res) => {
      resolveInitial = res;
    });
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'resolve_spec':
          return Promise.resolve(NEW_RESOLVED);
        case 'attach_spec':
          return Promise.resolve(NEW);
        case 'get_attached_spec':
          getCount += 1;
          // First call is the mount read (returns late); the attach read-back
          // confirms the new attachment.
          return getCount === 1 ? initialRead : Promise.resolve({ attached: NEW });
        default:
          return flowOnly(cmd);
      }
    });

    await renderProviders();
    const input = await screen.findByTestId('spec-source-input');
    fireEvent.change(input, { target: { value: '/tmp/new.md' } });
    fireEvent.click(screen.getByRole('button', { name: 'Resolve' }));
    await screen.findByTestId('spec-preview');
    const attach = await screen.findByRole('button', { name: 'Attach to flow' });
    await waitFor(() => expect(attach).toBeEnabled());
    fireEvent.click(attach);
    await waitFor(() =>
      expect(screen.getByTestId('spec-attached')).toHaveTextContent('New Attachment'),
    );

    // The delayed mount read now returns the stale attachment; it must be ignored.
    await act(async () => {
      resolveInitial({ attached: OLD });
    });
    expect(screen.getByTestId('spec-attached')).toHaveTextContent('New Attachment');
    expect(screen.getByTestId('spec-attached')).not.toHaveTextContent('Old Attachment');
  });

  it('surfaces an attachment made before load (C006-02)', async () => {
    const attached = { id: 'spec-9', title: 'Pre Attached', source: '/tmp/earlier.md' };
    h.invoke.mockImplementation((cmd: string) => {
      if (cmd === 'get_attached_spec') return Promise.resolve({ attached });
      return flowOnly(cmd);
    });

    await renderProviders();
    await waitFor(() =>
      expect(screen.getByTestId('spec-attached')).toHaveTextContent('Pre Attached'),
    );
    // No resolution happened; the attachment is shown on its own.
    expect(screen.queryByTestId('spec-preview')).not.toBeInTheDocument();
  });
});

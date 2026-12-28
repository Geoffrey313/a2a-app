import { beforeEach, describe, expect, it } from 'vitest';
import { devInvoke, resetDevFixtures } from './bridge';
import type {
  EngineProfileDto,
  LifecycleActionView,
  ProfileTest,
  RecoveryView,
} from './types';

// The development browser preview must render the agents views without a
// daemon, including the unavailable and license-error states on separate fixtures.
describe('devInvoke preview fixtures', () => {
  beforeEach(() => {
    resetDevFixtures();
  });

  it('serves the engine catalog and seeded profiles', async () => {
    const profiles = await devInvoke<EngineProfileDto[]>('list_engines');
    expect(profiles.map((p) => p.id)).toEqual(['preview-claude', 'preview-codex']);
    // The seeded profiles never carry a secret value, only a presence flag.
    expect(profiles.every((p) => !('secret' in p))).toBe(true);
  });

  it('reports unavailable and license_error on distinct fixtures', async () => {
    const unavailable = await devInvoke<ProfileTest>('test_engine', { id: 'preview-claude' });
    expect(unavailable.status).toBe('unavailable');

    const licenseError = await devInvoke<ProfileTest>('test_engine', {
      id: 'preview-codex',
      simulateLicenseInvalid: true,
    });
    expect(licenseError.status).toBe('license_error');

    const available = await devInvoke<ProfileTest>('test_engine', { id: 'preview-codex' });
    expect(available.status).toBe('available');
  });

  // The preview must not equate attachment with reconciliation (C015-05): after
  // a pause, recovery settles to Complete and Resume is authorized only once the
  // coordinator honors the published action with a correlated receipt.
  it('settles recovery only after the coordinator honors the paused action', async () => {
    const RUN = 'preview-run-1';
    // Pause the running run (version 1 -> 2).
    await devInvoke<LifecycleActionView>('flow_lifecycle', {
      runId: RUN,
      command: 'pause',
      expectedVersion: 1,
    });
    // Attach the run to its canonical review directory.
    await devInvoke('attach_flow_run', { runId: RUN, runDirectory: '/runs/preview/A2A-US-013' });

    // Attached, but the Pause still awaits the coordinator's receipt: recovery
    // is Incomplete and a Resume is refused.
    const beforeReceipt = await devInvoke<RecoveryView>('flow_recovery', { runId: RUN });
    expect(beforeReceipt.result).toBe('incomplete');
    await expect(
      devInvoke('flow_lifecycle', { runId: RUN, command: 'resume', expectedVersion: 2 }),
    ).rejects.toMatchObject({ code: 'reconciliation_incomplete' });

    // The coordinator honors the paused action with a correlated held receipt.
    (window as unknown as { __a2aPreviewHonor: (r: string) => void }).__a2aPreviewHonor(RUN);

    // Recovery now settles to Complete and the Resume proceeds.
    const afterReceipt = await devInvoke<RecoveryView>('flow_recovery', { runId: RUN });
    expect(afterReceipt.result).toBe('complete');
    const resumed = await devInvoke<LifecycleActionView>('flow_lifecycle', {
      runId: RUN,
      command: 'resume',
      expectedVersion: 2,
    });
    expect(resumed.state).toBe('running');
  });
});

import { beforeEach, describe, expect, it } from 'vitest';
import { devInvoke, resetDevFixtures } from './bridge';
import type { EngineProfileDto, ProfileTest } from './types';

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
});

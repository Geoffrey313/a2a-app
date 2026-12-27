import { describe, expect, it } from 'vitest';
import { buildOpenCommand, posixQuote } from './openCommand';

describe('openCommand', () => {
  it('quotes a plain path as a single-quoted literal', () => {
    expect(posixQuote('/home/you/ws/.a2a/config.yaml')).toBe(
      "'/home/you/ws/.a2a/config.yaml'",
    );
  });

  it('escapes a path that contains a space and an apostrophe', () => {
    // A folder like /home/you/My Stuff's ws must survive as one literal token.
    const quoted = posixQuote("/home/you/My Stuff's ws/config.yaml");
    expect(quoted).toBe("'/home/you/My Stuff'\\''s ws/config.yaml'");
  });

  it('builds the open command with both paths quoted', () => {
    const command = buildOpenCommand('/a b/config.yaml', '/a b/state');
    expect(command).toBe("A2A_CONFIG='/a b/config.yaml' A2AD_DATA_DIR='/a b/state' a2ad");
  });
});

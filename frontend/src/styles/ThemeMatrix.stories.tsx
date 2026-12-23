import type { CSSProperties } from "react";
import type { Meta, StoryObj } from "@storybook/react";
import { Badge } from "../primitives/Badge/Badge";
import { StatusIndicator } from "../primitives/StatusIndicator/StatusIndicator";

/**
 * Foundations catalog: renders the key surfaces and semantic tones so the theme
 * can be inspected in Light, Dark and System. The browser test-runner asserts
 * the rendered surfaces match the active theme tokens for each of these stories.
 */
function Swatches() {
  const surface: CSSProperties = {
    padding: 16,
    borderRadius: "var(--radius)",
    border: "1px solid var(--edge)",
  };
  return (
    <div style={{ display: "grid", gap: 16, maxWidth: 520 }}>
      <div data-expect-token="panel" style={{ ...surface, background: "var(--panel)", color: "var(--text)" }}>
        Panel surface with primary text
      </div>
      <div data-expect-token="base" style={{ ...surface, background: "var(--base)", color: "var(--secondary)" }}>
        Base surface with secondary text
      </div>
      <div style={{ display: "flex", gap: 8 }} aria-hidden="true">
        <span data-expect-token="sidebar" style={{ width: 44, height: 24, background: "var(--sidebar)" }} />
        <span data-expect-token="accent" style={{ width: 44, height: 24, background: "var(--accent)" }} />
      </div>
      <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
        <Badge tone="accent">Active</Badge>
        <Badge tone="violet">Review</Badge>
        <Badge tone="green">Verified</Badge>
        <Badge tone="amber">Waiting</Badge>
        <Badge tone="red">Error</Badge>
      </div>
      <div style={{ display: "flex", gap: 16, flexWrap: "wrap" }}>
        <StatusIndicator status="active" label="Running" />
        <StatusIndicator status="verified" label="Verified" />
        <StatusIndicator status="error" label="Failed" />
      </div>
    </div>
  );
}

const meta: Meta = {
  title: "Foundations/Theme matrix",
  render: () => <Swatches />,
};
export default meta;

type Story = StoryObj;

// globals drive the rendered theme; themeRequest is the independent source the
// browser recipe uses to compute the expected tokens (see test-runner.ts).
export const Light: Story = { globals: { theme: "light" }, parameters: { themeRequest: "light" } };
export const Dark: Story = { globals: { theme: "dark" }, parameters: { themeRequest: "dark" } };
export const System: Story = { globals: { theme: "system" }, parameters: { themeRequest: "system" } };

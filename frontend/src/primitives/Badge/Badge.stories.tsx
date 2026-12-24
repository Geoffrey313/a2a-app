import type { Meta, StoryObj } from "@storybook/react";
import { Badge } from "./Badge";

const meta: Meta<typeof Badge> = {
  title: "Primitives/Badge",
  component: Badge,
  args: { children: "Active", tone: "accent" },
};
export default meta;

type Story = StoryObj<typeof Badge>;

export const Tones: Story = {
  render: () => (
    <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
      <Badge tone="accent">Active</Badge>
      <Badge tone="violet">In review</Badge>
      <Badge tone="green">Verified</Badge>
      <Badge tone="amber">Waiting</Badge>
      <Badge tone="red">Error</Badge>
      <Badge tone="neutral">Idle</Badge>
    </div>
  ),
};
export const Disabled: Story = { args: { children: "Disabled", disabled: true } };
export const Loading: Story = { args: { loading: true, children: "Loading" } };
export const Removable: Story = {
  args: { children: "data-us-024", tone: "neutral", onRemove: () => undefined },
};

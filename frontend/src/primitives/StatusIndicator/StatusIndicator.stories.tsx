import type { Meta, StoryObj } from "@storybook/react";
import { StatusIndicator } from "./StatusIndicator";

const meta: Meta<typeof StatusIndicator> = {
  title: "Primitives/StatusIndicator",
  component: StatusIndicator,
  args: { status: "active", label: "Running" },
};
export default meta;

type Story = StoryObj<typeof StatusIndicator>;

export const Statuses: Story = {
  render: () => (
    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      <StatusIndicator status="active" label="Running" />
      <StatusIndicator status="review" label="In review" />
      <StatusIndicator status="verified" label="Verified" />
      <StatusIndicator status="waiting" label="Waiting for input" />
      <StatusIndicator status="error" label="Failed" />
      <StatusIndicator status="offline" label="Offline" />
    </div>
  ),
};
export const Loading: Story = { args: { status: "waiting", label: "Starting", loading: true } };
export const Disabled: Story = { args: { status: "idle", label: "Idle", disabled: true } };

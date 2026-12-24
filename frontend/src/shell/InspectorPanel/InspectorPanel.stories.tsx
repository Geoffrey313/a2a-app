import type { Meta, StoryObj } from "@storybook/react";
import { StatusIndicator } from "../../primitives/StatusIndicator/StatusIndicator";
import { InspectorPanel } from "./InspectorPanel";

const meta: Meta<typeof InspectorPanel> = {
  title: "Shell/InspectorPanel",
  component: InspectorPanel,
  args: { title: "Run details", onClose: () => undefined },
  decorators: [
    (Story) => (
      <div style={{ display: "flex", justifyContent: "flex-end", height: 420 }}>
        <Story />
      </div>
    ),
  ],
};
export default meta;

type Story = StoryObj<typeof InspectorPanel>;

export const Default: Story = {
  render: (args) => (
    <InspectorPanel {...args}>
      <StatusIndicator status="verified" label="Verified" />
      <p>DATA-US-024 integrated after independent review.</p>
    </InspectorPanel>
  ),
};

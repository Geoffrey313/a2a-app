import type { Meta, StoryObj } from "@storybook/react";
import { Plus } from "lucide-react";
import { Button } from "./Button";

const meta: Meta<typeof Button> = {
  title: "Primitives/Button",
  component: Button,
  args: { children: "Action", variant: "default" },
};
export default meta;

type Story = StoryObj<typeof Button>;

export const Default: Story = {};
export const Primary: Story = { args: { variant: "primary", children: "Start flow" } };
export const Ghost: Story = { args: { variant: "ghost" } };
export const Danger: Story = { args: { variant: "danger", children: "Cancel run" } };
export const Disabled: Story = { args: { disabled: true } };
export const Loading: Story = { args: { loading: true, children: "Starting" } };
export const WithIcon: Story = { args: { startIcon: <Plus size={14} />, children: "New" } };
export const IconOnly: Story = {
  args: { "aria-label": "Add item", startIcon: <Plus size={14} />, children: undefined },
};

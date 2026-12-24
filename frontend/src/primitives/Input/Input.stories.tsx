import type { Meta, StoryObj } from "@storybook/react";
import { Input } from "./Input";

const meta: Meta<typeof Input> = {
  title: "Primitives/Input",
  component: Input,
  args: { label: "Project reference", placeholder: "APP-US-001" },
};
export default meta;

type Story = StoryObj<typeof Input>;

export const Default: Story = {};
export const Disabled: Story = { args: { disabled: true, defaultValue: "APP-US-001" } };
export const Loading: Story = { args: { loading: true, defaultValue: "Resolving" } };
export const Invalid: Story = { args: { invalid: true, defaultValue: "??" } };

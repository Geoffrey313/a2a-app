import type { Meta, StoryObj } from "@storybook/react";
import { Select } from "./Select";

const options = [
  { value: "single", label: "Single review" },
  { value: "multi", label: "Multi review" },
];

const meta: Meta<typeof Select> = {
  title: "Primitives/Select",
  component: Select,
  args: { label: "Review mode", options },
};
export default meta;

type Story = StoryObj<typeof Select>;

export const Default: Story = {};
export const Disabled: Story = { args: { disabled: true } };
export const Loading: Story = { args: { loading: true } };

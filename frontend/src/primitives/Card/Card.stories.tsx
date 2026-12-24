import type { Meta, StoryObj } from "@storybook/react";
import { Card } from "./Card";

const meta: Meta<typeof Card> = {
  title: "Primitives/Card",
  component: Card,
  args: { header: "Recent project", children: "DATA-US-024 · 12 tickets" },
};
export default meta;

type Story = StoryObj<typeof Card>;

export const Static: Story = {};
export const Interactive: Story = {
  args: { interactive: true, onActivate: () => undefined },
};
export const Disabled: Story = { args: { interactive: true, disabled: true } };
export const Loading: Story = { args: { loading: true } };

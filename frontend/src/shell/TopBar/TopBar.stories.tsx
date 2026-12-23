import type { Meta, StoryObj } from "@storybook/react";
import { TopBar } from "./TopBar";

const meta: Meta<typeof TopBar> = {
  title: "Shell/TopBar",
  component: TopBar,
  args: { title: "Active flows", onOpenCommand: () => undefined },
};
export default meta;

type Story = StoryObj<typeof TopBar>;

export const Default: Story = {};
export const TitleOnly: Story = { args: { onOpenCommand: undefined } };

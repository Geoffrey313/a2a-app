import { useState } from "react";
import type { Meta, StoryObj } from "@storybook/react";
import { Activity, FolderGit2, LayoutDashboard, Settings, Workflow } from "lucide-react";
import { Sidebar, type SidebarGroup } from "./Sidebar";

const groups: SidebarGroup[] = [
  {
    id: "workspace",
    label: "Workspace",
    items: [
      { id: "overview", label: "Overview", icon: <LayoutDashboard size={15} /> },
      { id: "flows", label: "Active flows", icon: <Activity size={15} />, count: 3 },
      { id: "workflows", label: "Workflows", icon: <Workflow size={15} /> },
    ],
  },
  {
    id: "admin",
    label: "Admin",
    items: [
      { id: "projects", label: "Projects", icon: <FolderGit2 size={15} /> },
      { id: "settings", label: "Settings", icon: <Settings size={15} /> },
    ],
  },
];

const meta: Meta<typeof Sidebar> = {
  title: "Shell/Sidebar",
  component: Sidebar,
  decorators: [
    (Story) => (
      <div style={{ height: 420 }}>
        <Story />
      </div>
    ),
  ],
};
export default meta;

type Story = StoryObj<typeof Sidebar>;

function Interactive() {
  const [active, setActive] = useState("flows");
  return <Sidebar groups={groups} activeId={active} onSelect={setActive} />;
}

export const Default: Story = { render: () => <Interactive /> };

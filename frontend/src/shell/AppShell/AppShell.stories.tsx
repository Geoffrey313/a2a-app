import { useState } from "react";
import type { Meta, StoryObj } from "@storybook/react";
import { expect, userEvent, within } from "@storybook/test";
import { Activity, FolderGit2, LayoutDashboard, Settings } from "lucide-react";
import { Badge } from "../../primitives/Badge/Badge";
import { DataTable, type DataTableColumn } from "../../primitives/DataTable/DataTable";
import { StatusIndicator } from "../../primitives/StatusIndicator/StatusIndicator";
import { CommandPalette, type Command } from "../CommandPalette/CommandPalette";
import { InspectorPanel } from "../InspectorPanel/InspectorPanel";
import { Sidebar, type SidebarGroup } from "../Sidebar/Sidebar";
import { TopBar } from "../TopBar/TopBar";
import { AppShell } from "./AppShell";

interface Run {
  id: string;
  status: string;
  tickets: number;
}

const rows: Run[] = [
  { id: "DATA-US-024", status: "Verified", tickets: 12 },
  { id: "PORTAL-US-018", status: "Running", tickets: 7 },
  { id: "APP-US-999", status: "Queued", tickets: 0 },
];

const columns: Array<DataTableColumn<Run>> = [
  { key: "id", header: "Run" },
  {
    key: "status",
    header: "Status",
    render: (row) => <Badge tone={row.status === "Verified" ? "green" : "accent"}>{row.status}</Badge>,
  },
  { key: "tickets", header: "Tickets" },
];

const groups: SidebarGroup[] = [
  {
    id: "workspace",
    label: "Workspace",
    items: [
      { id: "overview", label: "Overview", icon: <LayoutDashboard size={15} /> },
      { id: "flows", label: "Active flows", icon: <Activity size={15} />, count: 3 },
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

const commands: Command[] = [
  { id: "new-flow", label: "New flow", run: () => undefined },
  { id: "open-settings", label: "Open settings", run: () => undefined },
];

function AppShellDemo() {
  const [active, setActive] = useState("flows");
  const [paletteOpen, setPaletteOpen] = useState(false);
  return (
    <>
      <AppShell
        sidebar={<Sidebar groups={groups} activeId={active} onSelect={setActive} />}
        topBar={<TopBar title="Active flows" onOpenCommand={() => setPaletteOpen(true)} />}
        inspector={
          <InspectorPanel title="Run details">
            <StatusIndicator status="verified" label="Verified" />
            <p>DATA-US-024 integrated after independent review.</p>
          </InspectorPanel>
        }
      >
        <h1>Active flows</h1>
        <DataTable columns={columns} rows={rows} getRowId={(row) => row.id} caption="Active flows" onRowActivate={() => undefined} />
      </AppShell>
      <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} commands={commands} />
    </>
  );
}

const meta: Meta<typeof AppShell> = {
  title: "Shell/AppShell",
  component: AppShell,
};
export default meta;

type Story = StoryObj<typeof AppShell>;

export const Full: Story = {
  render: () => (
    <div style={{ height: 560 }}>
      <AppShellDemo />
    </div>
  ),
};

export const Narrow: Story = {
  tags: ["focus-check"],
  render: () => (
    <div style={{ height: 560, width: 900, border: "1px solid var(--edge)" }}>
      <AppShellDemo />
    </div>
  ),
  // Native keyboard navigation of the rail in the narrow shell: the roving
  // tabindex moves focus between items with the arrow keys.
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const nav = canvas.getByRole("navigation", { name: "Primary" });
    const items = within(nav).getAllByRole("button");
    items[0].focus();
    await expect(items[0]).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    await expect(items[1]).toHaveFocus();
  },
};

export const Focus: Story = {
  tags: ["focus-check"],
  render: () => (
    <div style={{ height: 560 }}>
      <AppShellDemo />
    </div>
  ),
};

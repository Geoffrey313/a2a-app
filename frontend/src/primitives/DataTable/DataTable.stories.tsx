import type { Meta, StoryObj } from "@storybook/react";
import { Badge } from "../Badge/Badge";
import { DataTable, type DataTableColumn } from "./DataTable";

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

const meta: Meta<typeof DataTable<Run>> = {
  title: "Primitives/DataTable",
  component: DataTable,
  args: { columns, rows, getRowId: (row: Run) => row.id, caption: "Active flows" },
};
export default meta;

type Story = StoryObj<typeof DataTable<Run>>;

export const Default: Story = {};
export const Interactive: Story = { args: { onRowActivate: () => undefined } };
export const Loading: Story = { args: { loading: true } };
export const Empty: Story = { args: { rows: [], emptyText: "No active flows" } };

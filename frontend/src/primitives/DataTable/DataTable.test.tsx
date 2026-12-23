import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { DataTable, type DataTableColumn } from "./DataTable";

interface Run {
  id: string;
  tickets: number;
}

const rows: Run[] = [
  { id: "DATA-US-024", tickets: 12 },
  { id: "APP-US-999", tickets: 0 },
];

const columns: Array<DataTableColumn<Run>> = [
  { key: "id", header: "Run" },
  { key: "tickets", header: "Tickets" },
];

const base = { columns, getRowId: (row: Run) => row.id, caption: "Active flows" };

describe("DataTable", () => {
  it("renders rows under an accessible caption", () => {
    render(<DataTable {...base} rows={rows} />);
    expect(screen.getByRole("table", { name: "Active flows" })).toBeInTheDocument();
    expect(screen.getByText("DATA-US-024")).toBeInTheDocument();
  });

  it("loading: marks the table busy", () => {
    render(<DataTable {...base} rows={rows} loading />);
    expect(screen.getByRole("table")).toHaveAttribute("aria-busy", "true");
  });

  it("empty: shows the empty message", () => {
    render(<DataTable {...base} rows={[]} emptyText="No active flows" />);
    expect(screen.getByText("No active flows")).toBeInTheDocument();
  });

  it("disabled: is flagged and rows are not focusable", () => {
    render(<DataTable {...base} rows={rows} disabled onRowActivate={() => undefined} />);
    expect(screen.getByRole("table")).toHaveAttribute("aria-disabled", "true");
    expect(screen.getAllByRole("row").every((row) => !row.hasAttribute("tabindex"))).toBe(true);
  });

  it("focus: interactive rows are keyboard-focusable and activable", async () => {
    const onRowActivate = vi.fn();
    const user = userEvent.setup();
    render(<DataTable {...base} rows={rows} onRowActivate={onRowActivate} />);
    await user.tab();
    const firstRow = screen.getByText("DATA-US-024").closest("tr");
    expect(firstRow).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(onRowActivate).toHaveBeenCalledWith(rows[0]);
  });
});

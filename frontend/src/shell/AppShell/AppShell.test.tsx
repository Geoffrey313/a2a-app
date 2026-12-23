import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { AppShell } from "./AppShell";

describe("AppShell", () => {
  it("renders the navigation, header and main landmarks", () => {
    render(
      <AppShell
        sidebar={<nav aria-label="Primary">nav</nav>}
        topBar={<header>bar</header>}
        inspector={<aside aria-label="Inspector">inspect</aside>}
      >
        <h1>Overview</h1>
      </AppShell>,
    );
    expect(screen.getByRole("navigation", { name: "Primary" })).toBeInTheDocument();
    expect(screen.getByRole("banner")).toBeInTheDocument();
    expect(screen.getByRole("main")).toBeInTheDocument();
    expect(screen.getByRole("complementary", { name: "Inspector" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Overview" })).toBeInTheDocument();
  });

  it("renders without an inspector", () => {
    render(
      <AppShell sidebar={<nav aria-label="Primary">nav</nav>} topBar={<header>bar</header>}>
        <p>Content</p>
      </AppShell>,
    );
    expect(screen.queryByRole("complementary")).not.toBeInTheDocument();
    expect(screen.getByText("Content")).toBeInTheDocument();
  });
});

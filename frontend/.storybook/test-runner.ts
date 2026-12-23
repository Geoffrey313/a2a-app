import { getStoryContext, type TestRunnerConfig } from "@storybook/test-runner";
import { injectAxe, checkA11y } from "axe-playwright";

type Scheme = "light" | "dark";

// Expected rendered values resolved from light.css / dark.css. These are the
// verbatim prototype tokens, converted from hex to the rgb form that
// getComputedStyle returns. CA-02 asserts the real rendered surfaces match.
const EXPECTED: Record<Scheme, { base: string; text: string }> = {
  light: { base: "rgb(251, 251, 252)", text: "rgb(32, 33, 38)" },
  dark: { base: "rgb(32, 33, 38)", text: "rgb(237, 237, 240)" },
};

function emulatedScheme(): Scheme {
  return process.env.SB_COLOR_SCHEME === "dark" ? "dark" : "light";
}

const config: TestRunnerConfig = {
  async preVisit(page) {
    await page.emulateMedia({ colorScheme: emulatedScheme() });
  },
  async postVisit(page, context) {
    const story = await getStoryContext(page, context);

    // CA-02: read the theme actually applied to the DOM, then assert the
    // rendered surfaces and text match that theme's tokens. This catches a
    // surface that fails to switch with the theme. System-mode stories resolve
    // to the emulated OS preference (this suite runs for light and dark).
    const rendered = await page.evaluate(() => {
      const body = getComputedStyle(document.body);
      return {
        applied: document.documentElement.dataset.theme,
        background: body.backgroundColor,
        color: body.color,
      };
    });
    const applied = rendered.applied;
    if (applied !== "light" && applied !== "dark") {
      throw new Error(`No theme applied for story ${context.id}: data-theme=${String(applied)}`);
    }
    const expected = EXPECTED[applied];
    if (rendered.background !== expected.base || rendered.color !== expected.text) {
      throw new Error(
        `Rendered ${applied} theme mismatch for ${context.id}: background ${rendered.background} (expected ${expected.base}), color ${rendered.color} (expected ${expected.text})`,
      );
    }

    // CA-04: on focus stories the keyboard focus indicator must be visibly rendered.
    if (story.tags.includes("focus-check")) {
      await page.keyboard.press("Tab");
      const focus = await page.evaluate(() => {
        const element = document.activeElement;
        if (!element || element === document.body) {
          return null;
        }
        const s = getComputedStyle(element);
        return { outlineWidth: s.outlineWidth, outlineStyle: s.outlineStyle, boxShadow: s.boxShadow };
      });
      const hasIndicator =
        focus !== null &&
        ((parseFloat(focus.outlineWidth) > 0 && focus.outlineStyle !== "none") ||
          (focus.boxShadow !== "none" && focus.boxShadow !== ""));
      if (!hasIndicator) {
        throw new Error(`No visible focus indicator for story ${context.id} (${applied})`);
      }
    }

    // Inject a fresh axe for this check so no run-state can carry over between
    // stories on the reused page (axe throws "already running" otherwise).
    await injectAxe(page);
    await checkA11y(page, "#storybook-root", {
      detailedReport: false,
      axeOptions: {},
    });
  },
};

export default config;

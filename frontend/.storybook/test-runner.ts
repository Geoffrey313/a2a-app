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

// Representative component surfaces (not the body), so a panel that fails to
// switch with the theme is caught. Keyed by the data-expect-token attribute.
// Surface (background) tokens, verbatim from light.css / dark.css. Covers
// structural panels plus the primary button surface and the semantic status
// tones rendered by the StatusIndicator dot.
const TOKEN_RGB: Record<Scheme, Record<string, string>> = {
  light: {
    panel: "rgb(255, 255, 255)",
    base: "rgb(251, 251, 252)",
    sidebar: "rgb(242, 243, 245)",
    accent: "rgb(52, 107, 193)",
    primary: "rgb(37, 38, 43)",
    green: "rgb(40, 121, 79)",
    amber: "rgb(147, 102, 24)",
    red: "rgb(182, 75, 72)",
    violet: "rgb(117, 98, 167)",
    secondary: "rgb(72, 75, 83)",
  },
  dark: {
    panel: "rgb(37, 38, 44)",
    base: "rgb(32, 33, 38)",
    sidebar: "rgb(28, 29, 34)",
    accent: "rgb(147, 181, 241)",
    primary: "rgb(232, 233, 238)",
    green: "rgb(139, 207, 168)",
    amber: "rgb(227, 186, 115)",
    red: "rgb(240, 163, 160)",
    violet: "rgb(184, 168, 235)",
    secondary: "rgb(193, 194, 202)",
  },
};

// Text color tokens, for elements that set their own colour (data-expect-text-token).
const TEXT_RGB: Record<Scheme, Record<string, string>> = {
  light: { text: "rgb(32, 33, 38)", secondary: "rgb(72, 75, 83)", on: "rgb(255, 255, 255)" },
  dark: { text: "rgb(237, 237, 240)", secondary: "rgb(193, 194, 202)", on: "rgb(35, 36, 42)" },
};

// Representative stories that must carry the given surface tokens. If a story
// loses its instrumented surface (so the recipe would silently stop checking a
// real component), the missing target is turned into a failure. The set mirrors
// the mandatory recipe list in the plan (AppShell, Sidebar, Card, Button,
// StatusIndicator, Dialog).
const REQUIRED_SURFACES: Record<string, string[]> = {
  "primitives-card--static": ["panel"],
  "primitives-dialog--open": ["panel"],
  "primitives-button--primary": ["primary"],
  "primitives-statusindicator--statuses": ["accent", "violet", "green", "amber", "red"],
  "shell-appshell--full": ["base", "sidebar", "panel"],
  "shell-sidebar--default": ["sidebar"],
  "shell-topbar--default": ["panel"],
  "shell-inspectorpanel--default": ["panel"],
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

    // The expected theme comes from the story's requested mode plus the OS
    // emulation, independent of the DOM. A story that requests Dark but renders
    // Light therefore fails, instead of the recipe reading the applied value
    // back from the element it is meant to check.
    const requested = (story.parameters?.themeRequest as string | undefined) ?? "system";
    const resolved: Scheme = requested === "system" ? emulatedScheme() : (requested as Scheme);

    const rendered = await page.evaluate(() => {
      const bodyStyle = getComputedStyle(document.body);
      const swatches: Array<{ token: string; background: string }> = [];
      document.querySelectorAll<HTMLElement>("[data-expect-token]").forEach((el) => {
        swatches.push({
          token: el.getAttribute("data-expect-token") ?? "",
          background: getComputedStyle(el).backgroundColor,
        });
      });
      const texts: Array<{ token: string; color: string }> = [];
      document.querySelectorAll<HTMLElement>("[data-expect-text-token]").forEach((el) => {
        texts.push({
          token: el.getAttribute("data-expect-text-token") ?? "",
          color: getComputedStyle(el).color,
        });
      });
      return {
        applied: document.documentElement.dataset.theme,
        background: bodyStyle.backgroundColor,
        color: bodyStyle.color,
        swatches,
        texts,
      };
    });

    // CA-02: the applied theme and the body surfaces must match the resolved theme.
    if (rendered.applied !== resolved) {
      throw new Error(
        `Theme not applied for story ${context.id}: requested ${requested} resolves to ${resolved}, DOM has data-theme=${String(rendered.applied)}`,
      );
    }
    const expected = EXPECTED[resolved];
    if (rendered.background !== expected.base || rendered.color !== expected.text) {
      throw new Error(
        `Body ${resolved} mismatch for ${context.id}: background ${rendered.background} (expected ${expected.base}), color ${rendered.color} (expected ${expected.text})`,
      );
    }

    // CA-02: real component surfaces (Card, shell parts, Dialog panel, ...) must
    // switch with the theme too. The data-expect-token attribute is baked onto the
    // components themselves, so every story that renders one is checked, not only
    // the theme-matrix swatches.
    for (const swatch of rendered.swatches) {
      const want = TOKEN_RGB[resolved][swatch.token];
      if (want === undefined) {
        throw new Error(`Unknown data-expect-token "${swatch.token}" in story ${context.id}`);
      }
      if (swatch.background !== want) {
        throw new Error(
          `Surface token "${swatch.token}" ${resolved} mismatch for ${context.id}: ${swatch.background} (expected ${want})`,
        );
      }
    }

    // CA-02: component text colours that are set explicitly (not inherited) must
    // also resolve to the theme token.
    for (const text of rendered.texts) {
      const want = TEXT_RGB[resolved][text.token];
      if (want === undefined) {
        throw new Error(`Unknown data-expect-text-token "${text.token}" in story ${context.id}`);
      }
      if (text.color !== want) {
        throw new Error(
          `Text token "${text.token}" ${resolved} mismatch for ${context.id}: ${text.color} (expected ${want})`,
        );
      }
    }

    // CA-02: a representative story that lost its instrumented surface would stop
    // being checked silently. Turn a missing expected target into a failure.
    const required = REQUIRED_SURFACES[context.id];
    if (required) {
      const present = new Set(rendered.swatches.map((s) => s.token));
      const missing = required.filter((token) => !present.has(token));
      if (missing.length > 0) {
        throw new Error(
          `Story ${context.id} is missing expected surface target(s): ${missing.join(", ")}`,
        );
      }
    }

    // CA-04: on focus stories the keyboard focus must land on an interactive
    // element and show a visibly rendered indicator.
    if (story.tags.includes("focus-check")) {
      await page.keyboard.press("Tab");
      const focus = await page.evaluate(() => {
        const element = document.activeElement;
        if (!element || element === document.body) {
          return null;
        }
        const s = getComputedStyle(element);
        return {
          tag: element.tagName,
          outlineWidth: s.outlineWidth,
          outlineStyle: s.outlineStyle,
          boxShadow: s.boxShadow,
        };
      });
      const hasIndicator =
        focus !== null &&
        ((parseFloat(focus.outlineWidth) > 0 && focus.outlineStyle !== "none") ||
          (focus.boxShadow !== "none" && focus.boxShadow !== ""));
      if (!hasIndicator) {
        throw new Error(`No visible focus indicator for story ${context.id} (${resolved})`);
      }
    }

    // Inject a fresh axe for this check so no run-state can carry over between
    // stories on the reused page. Scan the whole body so modal portals rendered
    // outside #storybook-root are covered.
    await injectAxe(page);
    await checkA11y(page, "body", {
      detailedReport: false,
      // Isolated component stories are not wrapped in a page landmark, so the
      // page-level "region" best-practice rule is not meaningful here. Every
      // other rule (contrast, required children, listitem, button-name,
      // label-in-name) stays enabled.
      axeOptions: { rules: { region: { enabled: false } } },
    });

    // CA-05: when VISUAL_OUT is set, capture a real screenshot of each story in
    // the resolved theme. The light and dark runs produce the visual evidence
    // compared against the prototype (see frontend/VISUAL_REFERENCE.md).
    if (process.env.VISUAL_OUT) {
      await page.screenshot({ path: `${process.env.VISUAL_OUT}/${context.id}__${resolved}.png`, fullPage: true });
    }
  },
};

export default config;

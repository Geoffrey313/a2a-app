import { useEffect } from "react";
import type { Decorator, Preview } from "@storybook/react";
import { ThemeProvider } from "../src/theme/ThemeProvider";
import { useTheme } from "../src/theme/useTheme";
import type { ThemeMode } from "../src/theme/types";
import "../src/styles/index.css";

function ThemeSync({ mode }: { mode: ThemeMode }) {
  const { setMode } = useTheme();
  useEffect(() => {
    setMode(mode);
  }, [mode, setMode]);
  return null;
}

const withTheme: Decorator = (Story, context) => {
  const mode = (context.globals.theme ?? "system") as ThemeMode;
  return (
    <ThemeProvider defaultMode={mode}>
      <ThemeSync mode={mode} />
      <div style={{ padding: 16 }}>
        <Story />
      </div>
    </ThemeProvider>
  );
};

const preview: Preview = {
  globalTypes: {
    theme: {
      description: "Active theme",
      toolbar: {
        title: "Theme",
        icon: "paintbrush",
        items: [
          { value: "light", title: "Light" },
          { value: "dark", title: "Dark" },
          { value: "system", title: "System" },
        ],
        dynamicTitle: true,
      },
    },
  },
  initialGlobals: { theme: "system" },
  decorators: [withTheme],
  parameters: {
    controls: { expanded: true },
  },
};

export default preview;

/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  test: {
    globals: true,
    environment: "jsdom",
    setupFiles: ["./src/test/setup.ts"],
    css: true,
    testTimeout: 20000,
    hookTimeout: 20000,
    teardownTimeout: 15000,
    include: ["src/**/*.test.{ts,tsx}"],
  },
});

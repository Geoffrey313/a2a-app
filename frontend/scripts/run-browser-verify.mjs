// Serves the built Storybook and runs the test-runner twice, emulating a light
// then a dark OS preference. This exercises System-mode stories under both
// preferences and applies the mandatory rendered-style and focus assertions
// defined in .storybook/test-runner.ts. Run via: pnpm verify:browser
import { spawn } from "node:child_process";
import net from "node:net";

const HOST = "127.0.0.1";
const PORT = 6006;

function waitForPort(timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    const attempt = () => {
      const socket = net.connect(PORT, HOST);
      socket.once("connect", () => {
        socket.destroy();
        resolve();
      });
      socket.once("error", () => {
        socket.destroy();
        if (Date.now() > deadline) {
          reject(new Error(`Storybook did not start on ${HOST}:${PORT} within ${timeoutMs}ms`));
        } else {
          setTimeout(attempt, 300);
        }
      });
    };
    attempt();
  });
}

function run(command, args, env) {
  return new Promise((resolve) => {
    const child = spawn(command, args, { stdio: "inherit", env });
    child.on("exit", (code) => resolve(code ?? 1));
  });
}

const server = spawn(
  "pnpm",
  ["exec", "http-server", "storybook-static", "-p", String(PORT), "-a", HOST, "--silent"],
  { stdio: "inherit" },
);

let exitCode = 0;
try {
  await waitForPort(30000);
  for (const colorScheme of ["light", "dark"]) {
    console.log(`\n=== Browser verification: prefers-color-scheme ${colorScheme} ===`);
    const code = await run("pnpm", ["exec", "test-storybook", "--url", `http://${HOST}:${PORT}`], {
      ...process.env,
      SB_COLOR_SCHEME: colorScheme,
    });
    if (code !== 0) {
      exitCode = code;
      break;
    }
  }
} catch (error) {
  console.error(error.message);
  exitCode = 1;
} finally {
  server.kill("SIGTERM");
}

process.exit(exitCode);

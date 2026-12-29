import { once } from "node:events";
import { existsSync, mkdtempSync, rmdirSync } from "node:fs";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { describe, expect, it, vi } from "vitest";

const bundlePath = join(
  dirname(fileURLToPath(import.meta.url)),
  "../../dist/extensions/meridian-message/index.js",
);

describe.skipIf(!existsSync(bundlePath))("meridian-message bundle smoke", () => {
  it.each(["started", "swallowed", "replaced"])("holds a message until the prompt is %s", async (outcome) => {
    const bundle = await import(/* @vite-ignore */ pathToFileURL(bundlePath).href);
    const dir = mkdtempSync(join(tmpdir(), "pi-msg-"));
    const path = join(dir, "s");
    const handlers = new Map<string, Function>();
    const sendMessage = vi.fn();
    vi.stubEnv("_MERIDIAN_PI_CONTROL_SOCKET", path);
    vi.stubEnv("_MERIDIAN_PI_LAUNCH_PROMPT", "");
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    const timers = vi.spyOn(globalThis, "setTimeout");
    try {
      bundle.default({ on: (name: string, fn: Function) => handlers.set(name, fn), sendMessage });
      handlers.get("session_start")!({}, { mode: "tui", isIdle: () => outcome === "swallowed" });
      handlers.get("input")!({ source: "interactive" });
      const socket = connect(path);
      const answer = once(socket, "data");
      socket.write('{"type":"user_message","text":"hello"}\n');
      // Wait for the server to parse the request and arm the hold timer.
      while (!timers.mock.calls.some(([, delay]) => delay === 30_000)) {
        await new Promise((resolve) => setImmediate(resolve));
      }
      expect(sendMessage).not.toHaveBeenCalled();
      vi.advanceTimersByTime(29_999);
      if (outcome === "started") handlers.get("agent_start")!();
      if (outcome === "replaced") handlers.get("input")!({ source: "interactive" });
      vi.advanceTimersByTime(1);
      expect(JSON.parse(String((await answer)[0])).ok).toBe(outcome !== "replaced");
      expect(sendMessage.mock.calls).toEqual(outcome === "replaced" ? [] : [[
        { customType: "meridian-message", content: "hello", display: true },
        { triggerTurn: outcome === "swallowed" },
      ]]);
    } finally {
      handlers.get("session_shutdown")!();
      timers.mockRestore();
      vi.useRealTimers();
      vi.unstubAllEnvs();
      rmdirSync(dir);
    }
  });

  it("registers nothing without a control socket path", async () => {
    const bundle = await import(/* @vite-ignore */ pathToFileURL(bundlePath).href);
    const events: string[] = [];

    bundle.default({ on: (name: string) => events.push(name) });

    expect(events).toEqual([]);
  });

  it("registers only the hooks it needs when a path is set", async () => {
    const bundle = await import(/* @vite-ignore */ pathToFileURL(bundlePath).href);
    const events: string[] = [];
    process.env._MERIDIAN_PI_CONTROL_SOCKET = "/tmp/never-bound.sock";

    try {
      bundle.default({ on: (name: string) => events.push(name) });
    } finally {
      delete process.env._MERIDIAN_PI_CONTROL_SOCKET;
    }

    expect(events).toEqual([
      "session_start",
      "input",
      "agent_start",
      "agent_before_settle",
      "session_before_compact",
      "session_compact_failed",
      "session_before_tree",
      "session_shutdown",
    ]);
  });
});

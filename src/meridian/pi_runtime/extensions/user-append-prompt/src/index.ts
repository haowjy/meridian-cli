import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { CONFIG_DIR_NAME, getAgentDir, type ExtensionAPI, type ExtensionContext } from "@earendil-works/pi-coding-agent";

// Pi looks for APPEND_SYSTEM.md only when no --append-system-prompt is passed, and Meridian
// always passes one. This is Pi's own lookup (discoverAppendSystemPromptFile): the trusted
// project's file, else the user's, never both. It runs inside Pi because only Pi knows
// whether the project is trusted.
function readUserAppendPrompt(ctx: ExtensionContext): string | undefined {
  const candidates = [join(getAgentDir(), "APPEND_SYSTEM.md")];
  if (ctx.isProjectTrusted()) candidates.unshift(join(ctx.cwd, CONFIG_DIR_NAME, "APPEND_SYSTEM.md"));
  const path = candidates.find((candidate) => existsSync(candidate));
  return path === undefined ? undefined : readFileSync(path, "utf8").replace(/^\uFEFF/, "");
}

export default function userAppendPromptExtension(pi: ExtensionAPI): void {
  let userPrompt: string | undefined;

  // Once per session load, like Pi: an edit applies at /reload, not in the middle of a
  // session, where it would cost the prompt cache.
  pi.on("session_start", (_event, ctx) => {
    userPrompt = readUserAppendPrompt(ctx);
  });

  // Pi hands each run a fresh copy of the options, so the text is added once per run.
  pi.on("before_agent_start", (event) => {
    if (!userPrompt) return;
    const options = event.systemPromptOptions;
    options.appendSystemPrompt = options.appendSystemPrompt
      ? `${userPrompt}\n\n${options.appendSystemPrompt}`
      : userPrompt;
  });
}

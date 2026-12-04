"""Native settings files and Pi extension for explicit statusline setup."""

import os
from pathlib import Path

from meridian.lib.harness.agy.state import user_settings_path
from meridian.lib.harness.claude_sessions import resolve_claude_config_root
from meridian.lib.harness.pi_paths import resolve_pi_agent_dir

PI_MANAGED_HEADER = "// managed by meridian statusline"
PI_EXTENSION = f"""{PI_MANAGED_HEADER}
import type {{ ExtensionAPI }} from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {{
  for (const event of ["session_start", "turn_start"] as const) {{
    pi.on(event, (_event, ctx) => {{
      if (!ctx.hasUI) return;
      const mid = process.env.MERIDIAN_CHAT_ID || process.env.MERIDIAN_SPAWN_ID;
      const agent = process.env.MERIDIAN_SESSION_AGENT;
      ctx.ui.setStatus("meridian", mid && agent ? `${{agent}} ${{mid}}` : mid);
    }});
  }}
}}
"""


def statusline_targets() -> dict[str, tuple[Path, Path]]:
    """The settings or extension path and config root for each supported harness."""

    claude = resolve_claude_config_root(os.environ, Path.cwd())
    agy = user_settings_path()
    pi = resolve_pi_agent_dir()
    return {
        "claude": (claude / "settings.json", claude),
        "agy": (agy, agy.parent),
        "pi": (pi / "extensions" / "meridian-statusline.ts", pi),
    }

# ruff: noqa: I001

from __future__ import annotations

import threading

_bootstrapped = False
_bootstrap_imports: tuple[object, ...] = ()
_bootstrap_lock = threading.RLock()

HARNESS_EXTENSION_TOUCHPOINTS: tuple[str, ...] = (
    "src/meridian/lib/core/types.py (HarnessId member; help text and shortcuts derive from it)",
    (
        "src/meridian/lib/harness/<new_harness>.py "
        "(adapter, its HarnessContract and handled_fields, and the register_harness() "
        "call: LaunchPorts bind adapter, spec class, projection ports and semantics; "
        "ProcessPorts bind extractor, transport connections and idle, route and event ports)"
    ),
    (
        "src/meridian/lib/harness/__init__.py::_run_bootstrap() "
        "(import the adapter, projection and extractor modules so they register)"
    ),
    (
        "src/meridian/lib/harness/registry.py::HarnessRegistry.with_defaults() "
        "(import and register the adapter instance)"
    ),
    (
        "src/meridian/lib/harness/projections/project_<new_harness>*.py "
        "(spec to argv/env/transport payloads, with import-time drift guards)"
    ),
    (
        "src/meridian/lib/harness/projections/permissions_<new_harness>.py "
        "(the compile of the permission policy and its enforcement report; register the "
        "report and effective-network function as HarnessProjectionPorts)"
    ),
    ("src/meridian/lib/harness/extractors/<new_harness>.py (report, session and usage extraction)"),
    (
        "src/meridian/lib/harness/connections/<new_harness>_<transport>.py "
        "(streaming transport; only when the bundle declares one)"
    ),
    (
        "HarnessContract.workspace_roots, set in the adapter "
        "(ADD_DIR_ARGS, ENV, or the default NONE; `config show` lists the harnesses that "
        "take roots)"
    ),
    (
        "adapter read_last_model(), read_context_tokens(), native_session_evidence() and "
        "transcript_file_facts() (override to read the model and context size from, to "
        "repair, and to recognise passed by path, a native session file; the defaults read "
        "nothing, refuse `session repair --native` and recognise no file)"
    ),
    (
        "src/meridian/lib/config/harness_models.py::HarnessConfig "
        "(one field and profile model per harness; without it a `[harness.<id>]` table is "
        "dropped silently and harness_profile() returns None)"
    ),
    (
        "adapter bind_launch_paths() (bind the launch-artifact paths the spec reads: "
        "system prompt file, settings file, report output path)"
    ),
    (
        "src/meridian/lib/harness/command_ports.py::_LOADERS and a light COMMAND_PORTS "
        "module (only when the harness delivers child results itself, runs Meridian "
        "commands in shell tasks it can background, or ships an idle mod, as Pi and "
        "Claude do; short-lived commands read these without loading any adapter)"
    ),
    (
        "src/meridian/lib/ops/session_repair.py::_candidate_dirs() "
        "(optional: candidate listing without --native)"
    ),
    (
        "adapter native_store_shared, session_witnesses() and open_session_snapshot() "
        "(a store shared by many sessions, as OpenCode's database is), and "
        "reopen_projector() (a reopened view that differs from the stored events, as Pi's)"
    ),
    (
        "src/meridian/lib/harness/adapter_base.py::create_session_before_exec() "
        "(override only when Meridian must create the native session before exec, on a "
        "fresh launch or a fork, never a resume; an assign_session_id() override "
        "must then return LaunchIntent.precreated_session_id; "
        "HarnessPrelaunchState.route_payload hands in-memory facts to "
        "ProcessPorts.primary_message_route)"
    ),
)


def _run_bootstrap() -> None:
    global _bootstrapped
    global _bootstrap_imports

    # Import order is load-bearing.
    #
    # 1) Adapter modules register LaunchPorts and ProcessPorts as module-load side effects.
    # 2) Projection modules execute import-time drift guards.
    # 3) Extractor modules bind runtime-checkable Protocol implementations.
    # 4) Cross-adapter SpawnParams accounting runs after all registrations.
    from meridian.lib.harness.agy import adapter as _agy
    from meridian.lib.harness import claude as _claude
    from meridian.lib.harness import codex as _codex
    from meridian.lib.harness import opencode as _opencode
    from meridian.lib.harness import pi as _pi

    from meridian.lib.harness.projections import project_claude as _project_claude
    from meridian.lib.harness.projections import (
        project_codex_streaming as _project_codex_streaming,
    )
    from meridian.lib.harness.projections import (
        project_codex_subprocess as _project_codex_subprocess,
    )
    from meridian.lib.harness.projections import (
        project_opencode_streaming as _project_opencode_streaming,
    )
    from meridian.lib.harness.projections import (
        project_opencode_subprocess as _project_opencode_subprocess,
    )
    from meridian.lib.harness.projections import project_pi_rpc as _project_pi_rpc

    from meridian.lib.harness.extractors import claude as _claude_extractor
    from meridian.lib.harness.extractors import codex as _codex_extractor
    from meridian.lib.harness.extractors import opencode as _opencode_extractor
    from meridian.lib.harness.extractors import pi as _pi_extractor

    from meridian.lib.harness.bundle import registered_launch_ports
    from meridian.lib.harness.launch_spec import _enforce_spawn_params_accounting

    _bootstrap_imports = (
        _agy,
        _claude,
        _codex,
        _opencode,
        _pi,
        _project_claude,
        _project_codex_subprocess,
        _project_codex_streaming,
        _project_opencode_subprocess,
        _project_opencode_streaming,
        _project_pi_rpc,
        _claude_extractor,
        _codex_extractor,
        _opencode_extractor,
        _pi_extractor,
    )
    # The public registry accessor would re-enter ensure_bootstrap.
    _enforce_spawn_params_accounting(registered_launch_ports())
    _bootstrapped = True


def ensure_bootstrap() -> None:

    if _bootstrapped:
        return
    with _bootstrap_lock:
        if _bootstrapped:
            return
        _run_bootstrap()


__all__ = ["HARNESS_EXTENSION_TOUCHPOINTS", "ensure_bootstrap"]

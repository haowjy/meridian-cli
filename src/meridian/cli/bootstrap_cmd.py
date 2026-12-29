"""Top-level `meridian bootstrap` command."""

from __future__ import annotations

import sys
from typing import Annotated, Literal

from cyclopts import App, Parameter

from meridian.cli.invocation import get_global_options
from meridian.lib.core.types import harness_names_text


def register_bootstrap_command(app: App) -> None:
    def bootstrap(
        add: Annotated[
            list[str] | None,
            Parameter(
                name="--add",
                help="Package specifier(s) to install before launching bootstrap. Repeatable.",
            ),
        ] = None,
        link: Annotated[
            list[str] | None,
            Parameter(
                name="--link",
                consume_multiple=1,
                negative_iterable=(),
                help=(
                    "Harnesses to link before launching, separated by commas: "
                    "claude,codex,opencode,pi. Also takes agy, grok, agents, and a custom "
                    "directory with its dot: .mytool. An unknown name changes nothing. Spaces "
                    "and repeating the flag work too."
                ),
            ),
        ] = None,
        model: Annotated[
            str,
            Parameter(name=["--model", "-m"], help="Model id or alias for primary harness."),
        ] = "",
        harness: Annotated[
            str | None,
            Parameter(
                name="--harness",
                help=f"Force harness id ({harness_names_text()}).",
            ),
        ] = None,
        agent: Annotated[
            str | None,
            Parameter(name=["--agent", "-a"], help="Agent profile name for bootstrap."),
        ] = None,
        work: Annotated[
            str,
            Parameter(name="--work", help="Attach the bootstrap session to a work item id."),
        ] = "",
        yolo: Annotated[
            bool,
            Parameter(name="--yolo", help="Skip harness safety prompts."),
        ] = False,
        approval: Annotated[
            str | None,
            Parameter(
                name="--approval",
                help=(
                    "Approval mode: default, confirm, auto (approves without prompting; scope "
                    "varies by harness), never (no prompts)."
                ),
            ),
        ] = None,
        autocompact: Annotated[
            int | None,
            Parameter(name="--autocompact", help="Autocompact token threshold (minimum 1000)."),
        ] = None,
        autocompact_pct: Annotated[
            int | None,
            Parameter(
                name="--autocompact-pct",
                help="Percentage of context window for autocompact (1-100).",
            ),
        ] = None,
        effort: Annotated[
            str | None,
            Parameter(name="--effort", help="Effort level: none, low, medium, high, xhigh, max."),
        ] = None,
        sandbox: Annotated[
            str | None,
            Parameter(name="--sandbox", help="Sandbox mode."),
        ] = None,
        network: Annotated[
            Literal["allow", "deny", "allowlist"] | None,
            Parameter(name="--network", help="Shell network mode: allow, deny, or allowlist."),
        ] = None,
        network_allow: Annotated[
            tuple[str, ...],
            Parameter(
                name="--network-allow",
                help=(
                    "Add a host to the shell network allow set (repeatable); dropped "
                    "unless the network mode is allowlist."
                ),
                negative_iterable=(),
            ),
        ] = (),
        network_deny: Annotated[
            tuple[str, ...],
            Parameter(
                name="--network-deny",
                help="Add a host to the shell network deny set (repeatable).",
                negative_iterable=(),
            ),
        ] = (),
        timeout: Annotated[
            float | None,
            Parameter(name="--timeout", help="Maximum runtime in minutes."),
        ] = None,
        dry_run: Annotated[
            bool,
            Parameter(name="--dry-run", help="Preview launch command without starting harness."),
        ] = False,
    ) -> None:
        """Launch a primary agent session with installed bootstrap docs."""

        from meridian.cli import primary_launch
        from meridian.cli.mars_passthrough import resolve_init_project_root
        from meridian.lib.ops.init_ops import run_init_flow

        if yolo and approval is not None:
            raise ValueError("Cannot combine --yolo with --approval.")
        if (add or link) and dry_run:
            raise ValueError("Cannot combine setup flags (--add/--link) with --dry-run.")

        explicit_harness = harness.strip() if harness is not None and harness.strip() else None
        options = get_global_options()
        global_harness = options.harness
        if global_harness and explicit_harness and global_harness != explicit_harness:
            raise ValueError(
                f"Conflicting harness selections: '{global_harness}' and '{explicit_harness}'."
            )

        project_root = None
        if add or link:
            project_root = resolve_init_project_root(None)
            run_init_flow(
                project_root=project_root,
                add_sources=add or [],
                link_targets=link or [],
                output_format="text",
            )

        started_with_terminal = sys.stdout.isatty()
        output = primary_launch.run_primary_launch(
            project_root=project_root,
            continue_ref=None,
            fork_ref=None,
            fork_fresh_ref=None,
            model=model,
            harness=global_harness or explicit_harness,
            agent=agent,
            work=work,
            task_dir=None,
            yolo=yolo,
            approval=approval,
            autocompact=autocompact,
            autocompact_pct=autocompact_pct,
            effort=effort,
            sandbox=sandbox,
            network=network,
            network_allow=network_allow,
            network_deny=network_deny,
            timeout=timeout,
            dry_run=dry_run,
            passthrough=options.passthrough_args,
            include_bootstrap_documents=True,
        )
        primary_launch.finish_primary_launch(output, started_with_terminal=started_with_terminal)

    app.command(bootstrap, name="bootstrap")


__all__ = ["register_bootstrap_command"]

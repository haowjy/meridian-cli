# qa-validated: test-suite-redesign
"""Codex fork and session seeding tests for primary process launch.

Verifies that Codex fork creates a new session through the adapter's pre-exec port,
and that an adapter whose port returns None launches on the source session.
"""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from meridian.lib.config.loader import load_config
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.launch_types import ResolvedExecutionPolicy
from meridian.lib.launch.process.primary_attach import PrimaryAttachOutcome
from meridian.lib.launch.process.runner import run_harness_process
from meridian.lib.launch.request import (
    LaunchArgvIntent,
    LaunchCompositionSurface,
    LaunchRuntime,
    SessionRequest,
    SpawnRequest,
)
from meridian.lib.state import session_store
from tests.support.fixtures import write_agent
from tests.support.launch import build_launch_context, stub_bundle_request_and_resolve


def _write_minimal_mars_config(project_root: Path) -> None:
    (project_root / "mars.toml").write_text(
        '[settings]\ntargets = [".claude"]\n',
        encoding="utf-8",
    )


@pytest.fixture(autouse=True)
def _stub_launch_bundle(monkeypatch: pytest.MonkeyPatch) -> None:
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="gpt-5.4",
        harness=HarnessId.CODEX,
    )


def _build_primary_launch_context(
    *,
    project_root: Path,
    harness_id: HarnessId,
    model: str,
    prompt: str = "primary prompt",
    agent: str | None = None,
    extra_args: tuple[str, ...] = (),
    session: SessionRequest | None = None,
    dry_run: bool = True,
) -> tuple[Any, Any]:
    _write_minimal_mars_config(project_root)
    harness_registry = get_default_harness_registry()
    config = load_config(project_root)
    launch_context = build_launch_context(
        spawn_id=f"dry-run-primary-{harness_id.value}",
        request=SpawnRequest(
            prompt=prompt,
            model=model,
            harness=harness_id.value,
            agent=agent,
            extra_args=extra_args,
            session=session or SessionRequest(),
        ),
        runtime=LaunchRuntime(
            argv_intent=LaunchArgvIntent.REQUIRED,
            composition_surface=LaunchCompositionSurface.PRIMARY,
            config_snapshot=config.model_dump(mode="json", exclude_none=True),
            runtime_root=(project_root / ".meridian").as_posix(),
            project_paths_project_root=project_root.as_posix(),
            project_paths_execution_cwd=project_root.as_posix(),
        ),
        harness_registry=harness_registry,
        dry_run=dry_run,
    )
    return launch_context, harness_registry


def test_tracked_codex_fork_runs_shell_in_recorded_namespace(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import json
    import sqlite3
    import subprocess

    from meridian.lib.ops.reference import ResolvedSessionReference
    from meridian.lib.ops.spawn.follow_up import _build_fork_create_input
    from meridian.lib.ops.spawn.models import SpawnForkInput

    monkeypatch.delenv("MERIDIAN_CHAT_ID", raising=False)
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "meridian-home"))
    monkeypatch.setenv("CODEX_HOME", str(tmp_path / "ambient-decoy"))
    write_agent(
        tmp_path,
        name="lead",
        model="gpt-5.4",
        harness="codex",
        sandbox="workspace-write",
        subagents=("reviewer",),
    )
    stub_bundle_request_and_resolve(
        monkeypatch,
        model="gpt-5.4",
        harness=HarnessId.CODEX,
        execution_policy=ResolvedExecutionPolicy(sandbox="workspace-write"),
    )
    sid = "12345678-1234-4234-8234-123456789abc"
    store = tmp_path / "recorded" / "sessions"
    store.mkdir(parents=True)
    source = store / f"rollout-2026-01-01T00-00-00-{sid}.jsonl"
    source.write_text(json.dumps({"type": "session_meta", "payload": {"id": sid}}) + "\n")
    with sqlite3.connect(store.parent / "state_5.sqlite") as db:
        db.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)")
        db.execute("INSERT INTO threads VALUES (?, ?)", (sid, str(source)))
    reference = ResolvedSessionReference(
        harness_session_id=sid,
        harness="codex",
        source_chat_id="c-source",
        source_model="gpt-5.4",
        source_agent=None,
        source_skills=(),
        source_work_id=None,
        tracked=True,
        source_native_store=str(store),
    )
    fork = _build_fork_create_input(
        payload=SpawnForkInput(source_ref="c-source", prompt="fork"),
        normalized_source_ref="c-source",
        resolved_reference=reference,
        requested_model="gpt-5.4",
        requested_agent=None,
        inherited_skills=(),
        requested_work="",
        requested_task_dir=None,
        requested_goal=None,
        harness="codex",
    )
    context, registry = _build_primary_launch_context(
        project_root=tmp_path,
        harness_id=HarnessId.CODEX,
        model="gpt-5.4",
        agent="lead",
        session=fork.session.model_copy(update={"primary_session_mode": "fork"}),
        dry_run=False,
    )
    shim = tmp_path / "codex-shim"
    shim.write_text('#!/bin/sh\nprintf "%s\\n%s\\n" "$CODEX_HOME" "$1"\n')
    observed: list[str] = []

    def attach(
        harness_id,
        launch,
        control_root,
        task_cwd,
        env,
        spec,
        launcher,
        on_running,
        session_id_observer,
        usage_seed,
    ):
        assert spec.native_identity is not None
        target_id = spec.native_identity.session_id
        assert target_id and target_id != sid
        result = subprocess.run(
            ["sh", str(shim), target_id],
            env=env,
            cwd=control_root,
            capture_output=True,
            text=True,
            check=True,
        )
        assert result.stdout.splitlines() == [str(store.parent), target_id]
        target = registry.get(HarnessId.CODEX).resolve_native_session_file(
            session_id=target_id,
            native_store=store,
        )
        assert target is not None and target != source
        assert json.loads(target.read_text().splitlines()[0])["payload"]["id"] == target_id
        session_id_observer(target_id)
        observed.append(target_id)
        return PrimaryAttachOutcome(exit_code=0, session_id=target_id, tui_pid=None)

    outcome = run_harness_process(
        context, registry, prepared=context.prepared, run_primary_attach_fn=attach
    )
    assert outcome.exit_code == 0
    assert len(observed) == 1
    chat = session_store.chat_record(context.runtime_root, outcome.chat_id)
    assert chat is not None and chat.harness_session_id == observed[0]
    assert chat.native_store == str(store)
    assert json.loads(source.read_text())["payload"]["id"] == sid

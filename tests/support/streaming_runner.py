# qa-validated: test-suite-redesign
# qa-validated: pi-rpc-quiescence
"""Shared fakes for streaming runner lifecycle tests."""

from __future__ import annotations

import asyncio
import importlib
from pathlib import Path

import pytest

from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.domain import Spawn
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import (
    ConnectionCapabilities,
    ConnectionConfig,
    RawHarnessEvent,
    StopProgressCallback,
    StopResult,
)
from meridian.lib.harness.launch_spec import ResolvedLaunchSpec
from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.harness.semantics import (
    PrimaryEventScope,
)
from meridian.lib.launch.request import (
    LaunchArgvIntent,
    LaunchRuntime,
    SpawnRequest,
)
from meridian.lib.platform.process_scope import fallback as process_scope_fallback
from meridian.lib.platform.process_scope.base import ProcessScopeSnapshot
from meridian.lib.state import spawn_store
from meridian.lib.state.paths import resolve_project_runtime_root_for_write
from tests.support.launch import build_launch_context
from tests.support.launch_paths import launch_paths
from tests.support.pi_extensions import configure_pi_extension_projection

streaming_runner_module = importlib.import_module("meridian.lib.launch.streaming_runner")


@pytest.fixture(autouse=True)
def _pi_extension_projection_fixture(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    configure_pi_extension_projection(monkeypatch, tmp_path)


class FakeControlSocketServer:
    def __init__(self, socket_path: Path, route: object) -> None:
        _ = route
        self.socket_path = socket_path

    async def start(self) -> None:
        self.socket_path.parent.mkdir(parents=True, exist_ok=True)

    async def stop(self) -> None:
        return None


class _IdleResidentBackend:
    def set_awaiting_done(self, awaiting_done: bool) -> None:
        _ = awaiting_done


class _ReportThenHangConnection:
    def __init__(self, request_handler: object | None = None) -> None:
        _ = request_handler
        self.state = "created"
        self._spawn_id = SpawnId("")
        self._project_root: Path | None = None
        self._session_id = "thread-watchdog"
        self._resident_backend = _IdleResidentBackend()
        self.capabilities = ConnectionCapabilities(
            mid_turn_injection="interrupt_restart",
            supports_steer=True,
            supports_cancel=True,
            runtime_model_switch=False,
        )

    @property
    def harness_id(self) -> HarnessId:
        return HarnessId.CODEX

    @property
    def spawn_id(self) -> SpawnId:
        return self._spawn_id

    @property
    def session_id(self) -> str | None:
        return self._session_id

    @property
    def subprocess_pid(self) -> int | None:
        return 4242

    @property
    def primary_event_scope(self) -> None:
        return None

    def observe_event_semantics(self, semantics: object) -> None:
        _ = semantics

    def native_task_source(self) -> None:
        return None

    def drain_plan(self, context: object) -> None:
        _ = context
        return None

    @property
    def resident_backend(self) -> object:
        return self._resident_backend

    async def start(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:
        plan = spec.native_identity
        if plan is not None and plan.session_id is not None:
            self._session_id = plan.session_id
        self._spawn_id = config.launch.spawn_id
        self._project_root = config.control_root
        self.state = "connected"

    async def stop(
        self,
        *,
        reason: str | None = None,
        progress: StopProgressCallback | None = None,
    ) -> StopResult:
        _ = reason, progress
        self.state = "stopped"
        return StopResult()

    def backend_dead(self) -> bool:
        return False

    def health(self) -> bool:
        return self.state == "connected"

    async def send_user_message(self, text: str) -> DeliveryKind:
        _ = text
        return DeliveryKind.ACKNOWLEDGED

    async def send_cancel(self) -> None:
        return None

    async def events(self):  # type: ignore[no-untyped-def]
        project_root = self._project_root
        assert project_root is not None
        runtime_root = resolve_project_runtime_root_for_write(project_root)
        spawn_dir = launch_paths(runtime_root, self._spawn_id).dir
        spawn_dir.mkdir(parents=True, exist_ok=True)
        (spawn_dir / "report.md").write_text(
            "# Done\n\nWatchdog fallback completed.\n",
            encoding="utf-8",
        )
        yield RawHarnessEvent(
            event_type="item/completed",
            harness_id="codex",
            payload={
                "item": {"id": "msg-1", "type": "agentMessage", "text": "done"},
                "threadId": self._session_id,
                "turnId": "turn-1",
            },
        )
        await asyncio.Event().wait()


class _OpenCodeTerminalWithScopeConnection:
    def __init__(self, request_handler: object | None = None) -> None:
        _ = request_handler
        self.state = "created"
        self._spawn_id = SpawnId("")
        self._project_root: Path | None = None
        self._session_id = "session-opencode-cleanup"
        self._resident_backend = _IdleResidentBackend()
        self._scope_snapshot: ProcessScopeSnapshot | None = ProcessScopeSnapshot(
            scope_id="backend",
            owner_policy="spawn_owned",
            owner_id="",
            role="harness_backend",
            containment="pid_tree_fallback",
            root_pid=73737,
            root_created_at_epoch=12_345.0,
            pgid=None,
            job_name=None,
            degraded_reason=None,
        )
        self.capabilities = ConnectionCapabilities(
            mid_turn_injection="http_post",
            supports_steer=False,
            supports_cancel=True,
            runtime_model_switch=False,
        )

    @property
    def harness_id(self) -> HarnessId:
        return HarnessId.OPENCODE

    @property
    def spawn_id(self) -> SpawnId:
        return self._spawn_id

    @property
    def session_id(self) -> str | None:
        return self._session_id

    @property
    def subprocess_pid(self) -> int | None:
        return self._scope_snapshot.root_pid if self._scope_snapshot is not None else None

    @property
    def primary_event_scope(self) -> PrimaryEventScope | None:
        return PrimaryEventScope(HarnessId.OPENCODE, self._session_id)

    def observe_event_semantics(self, semantics: object) -> None:
        _ = semantics

    def native_task_source(self) -> None:
        return None

    def drain_plan(self, context: object) -> None:
        _ = context
        return None

    @property
    def resident_backend(self) -> object:
        return self._resident_backend

    @property
    def scope_snapshot(self) -> ProcessScopeSnapshot | None:
        return self._scope_snapshot

    async def start(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:
        plan = spec.native_identity
        if plan is not None and plan.session_id is not None:
            self._session_id = plan.session_id
        self._spawn_id = config.launch.spawn_id
        self._project_root = config.control_root
        current_scope = self._scope_snapshot
        assert current_scope is not None
        self._scope_snapshot = ProcessScopeSnapshot(
            scope_id=current_scope.scope_id,
            owner_policy=current_scope.owner_policy,
            owner_id=str(config.launch.spawn_id),
            role=current_scope.role,
            containment=current_scope.containment,
            root_pid=current_scope.root_pid,
            root_created_at_epoch=current_scope.root_created_at_epoch,
            pgid=current_scope.pgid,
            job_name=current_scope.job_name,
            degraded_reason=current_scope.degraded_reason,
        )
        self.state = "connected"

    async def stop(
        self,
        *,
        reason: str | None = None,
        progress: StopProgressCallback | None = None,
    ) -> StopResult:
        _ = reason, progress
        scope = self._scope_snapshot
        if scope is not None:
            process_scope_fallback.terminate_tree_sync(
                pid=scope.root_pid,
                created_at_epoch=scope.root_created_at_epoch,
                grace_secs=5.0,
                reason="stop_called",
                scope_id=scope.scope_id,
            )
        self.state = "stopped"
        self._scope_snapshot = None
        return StopResult()

    def backend_dead(self) -> bool:
        return False

    def health(self) -> bool:
        return self.state == "connected"

    async def send_user_message(self, text: str) -> DeliveryKind:
        _ = text
        return DeliveryKind.ACKNOWLEDGED

    async def send_cancel(self) -> None:
        return None

    async def events(self):  # type: ignore[no-untyped-def]
        project_root = self._project_root
        assert project_root is not None
        runtime_root = resolve_project_runtime_root_for_write(project_root)
        spawn_dir = launch_paths(runtime_root, self._spawn_id).dir
        spawn_dir.mkdir(parents=True, exist_ok=True)
        (spawn_dir / "report.md").write_text("# Done\n\nOpenCode completed.\n", encoding="utf-8")
        yield RawHarnessEvent(
            event_type="session.idle",
            harness_id=HarnessId.OPENCODE.value,
            payload={
                "type": "session.idle",
                "sessionID": self._session_id,
            },
        )


def _build_request() -> SpawnRequest:
    return SpawnRequest(
        model="gpt-5.3-codex",
        harness=HarnessId.CODEX.value,
        prompt="hello",
    )


def _build_opencode_request() -> SpawnRequest:
    return SpawnRequest(
        model="openai/gpt-5.4",
        harness=HarnessId.OPENCODE.value,
        prompt="hello",
    )


async def _execute_with_context(
    run: Spawn,
    *,
    request: SpawnRequest,
    project_root: Path,
    runtime_root: Path,
    registry: HarnessRegistry,
    execution_cwd: Path | None = None,
    config_snapshot: dict[str, object] | None = None,
    **kwargs: object,
) -> int:
    resolved_execution_cwd = execution_cwd or project_root.resolve()
    launch_context = build_launch_context(
        spawn_id=str(run.spawn_id),
        request=request,
        runtime=LaunchRuntime(
            argv_intent=LaunchArgvIntent.SPEC_ONLY,
            config_snapshot=config_snapshot or {},
            runtime_root=runtime_root.as_posix(),
            project_paths_project_root=project_root.as_posix(),
            project_paths_execution_cwd=resolved_execution_cwd.as_posix(),
        ),
        harness_registry=registry,
    )
    from meridian.lib.launch.session_scope import SessionAttempt
    from meridian.lib.state import session_store, spawn_store

    if "session_attempt" not in kwargs:
        chat_id = session_store.start_session(
            runtime_root, str(launch_context.harness.id), "", "", spawn_id=str(run.spawn_id)
        ).chat_id
        record = session_store.chat_record(runtime_root, chat_id)
        assert record is not None
        spawn_store.update_spawn(runtime_root, run.spawn_id, chat_id=chat_id)
        kwargs["session_attempt"] = SessionAttempt(
            runtime_root, chat_id, record.session_instance_id, "attempt-1", record, run.spawn_id
        )
    return await streaming_runner_module.execute_with_streaming(
        run,
        request=request,
        launch_context=launch_context,
        project_root=project_root,
        launch=launch_paths(runtime_root, run.spawn_id),
        **kwargs,
    )


class ClaudeSeedConnection:
    observed_start_session_id: str | None = None

    def __init__(self, request_handler: object | None = None) -> None:
        _ = request_handler
        self.state = "created"
        self._spawn_id = SpawnId("")
        self._project_root: Path | None = None
        self.capabilities = ConnectionCapabilities(
            mid_turn_injection="none",
            supports_steer=False,
            supports_cancel=False,
            runtime_model_switch=False,
        )

    @property
    def harness_id(self) -> HarnessId:
        return HarnessId.CLAUDE

    @property
    def spawn_id(self) -> SpawnId:
        return self._spawn_id

    @property
    def session_id(self) -> str | None:
        return None

    @property
    def subprocess_pid(self) -> int | None:
        return 5252

    @property
    def primary_event_scope(self) -> None:
        return None

    def observe_event_semantics(self, semantics: object) -> None:
        _ = semantics

    def native_task_source(self) -> None:
        return None

    def drain_plan(self, context: object) -> None:
        _ = context
        return None

    @property
    def resident_backend(self) -> None:
        return None

    async def start(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:
        self._spawn_id = config.launch.spawn_id
        self._project_root = config.control_root
        runtime_root = resolve_project_runtime_root_for_write(config.control_root)
        row = spawn_store.get_spawn(runtime_root, config.launch.spawn_id)
        assert row is not None
        self.__class__.observed_start_session_id = row.harness_session_id
        assert row.harness_session_id == spec.native_identity.session_id
        self.state = "connected"

    async def stop(self) -> None:
        self.state = "stopped"

    def health(self) -> bool:
        return self.state == "connected"

    async def send_user_message(self, text: str) -> DeliveryKind:
        _ = text
        return DeliveryKind.ACKNOWLEDGED

    async def send_cancel(self) -> None:
        return None

    async def events(self):  # type: ignore[no-untyped-def]
        assert self._project_root is not None
        runtime_root = resolve_project_runtime_root_for_write(self._project_root)
        log_dir = launch_paths(runtime_root, self._spawn_id).dir
        (log_dir / "report.md").write_text("seeded claude complete", encoding="utf-8")
        yield RawHarnessEvent(
            event_type="result",
            harness_id="claude",
            payload={"type": "result", "result": "seeded claude complete"},
        )

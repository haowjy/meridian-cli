"""Pins continue policy resolution for append_instructions across model and snapshot cases."""

from __future__ import annotations

from pathlib import Path
from typing import TYPE_CHECKING, Literal

if TYPE_CHECKING:
    import pytest

from meridian.lib.catalog.catalog_session import CatalogSession
from meridian.lib.config.models import MeridianConfig
from meridian.lib.core.domain import AppendInstructionPiece
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.overrides import RuntimeOverrides
from meridian.lib.core.permission_policy import SandboxDerivedNetwork
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.registry import HarnessRegistry, get_default_harness_registry
from meridian.lib.launch import bundle_adapter
from meridian.lib.launch.policies import (
    LaunchCompositionSurface,
    SurfacePolicyInput,
    resolve_launch_policy,
)
from meridian.lib.launch.request import SessionRequest
from meridian.lib.state.session_store import ConversationModelSelection

_LUNA_OLD = AppendInstructionPiece(source="alias", name="luna", text="OLD_LUNA")
_LUNA_NEW = AppendInstructionPiece(source="alias", name="luna", text="NEW_LUNA")
_TERRA_MODEL = AppendInstructionPiece(source="alias", name="terra", text="TERRA_MODEL")
_TERRA_AGENT = AppendInstructionPiece(source="agent", name="coder", text="TERRA_AGENT")


def _fake_bundle(
    *,
    model: str,
    harness: HarnessId = HarnessId.CODEX,
    append_instructions: tuple[AppendInstructionPiece, ...] = (),
) -> bundle_adapter.BundleResult:
    return bundle_adapter.BundleResult(
        agent_source_path=None,
        selection_report={},
        model=model,
        model_token=model,
        provider_constraint=None,
        harness=harness,
        harness_model=model,
        catalog_row=None,
        execution_policy=ResolvedExecutionPolicy(),
        network=SandboxDerivedNetwork(),
        provenance={"harness_source": "cli"},
        warnings=(),
        tool_rules=(),
        platform_tool_rules=(),
        skills_loaded=(),
        skills_available=(),
        skills_missing=(),
        subagents=(),
        append_instructions=append_instructions,
    )


def _continue_surface(
    tmp_path: Path,
    *,
    snapshot: LaunchPolicySnapshot | None,
    requested_model: str,
    selection_source: Literal["explicit_override", "initial_launch"] = "initial_launch",
    literal_model: bool = False,
) -> SurfacePolicyInput:
    registry: HarnessRegistry = get_default_harness_registry()
    catalog = CatalogSession(project_root=tmp_path)
    intent = ConversationModelSelection(
        requested_token=requested_model,
        # A recorded canonical ID is what makes the replayed model a literal one.
        canonical_model_id=requested_model if literal_model else None,
        selection_source=selection_source,
    )
    return SurfacePolicyInput(
        surface=LaunchCompositionSurface.PRIMARY,
        catalog=catalog,
        mars_agents=None,
        layers=(
            RuntimeOverrides(
                model=requested_model if selection_source == "explicit_override" else None
            ),
            RuntimeOverrides(),
        ),
        config_overrides=RuntimeOverrides(),
        config=MeridianConfig(),
        harness_registry=registry,
        policy_snapshot=snapshot,
        continuation=SessionRequest(
            requested_harness_session_id="019d0000-0000-7000-8000-000000000001",
            continue_harness="codex",
            continue_source_ref="c1",
            conversation_intent=intent,
        ),
        models_readonly=True,
    )


def test_continue_append_instructions_table(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls: list[bundle_adapter.BundleRequest] = []
    missing_agents: set[str] = set()

    def fake_request_and_resolve(
        request: bundle_adapter.BundleRequest,
        *,
        harness_registry: HarnessRegistry,
    ) -> bundle_adapter.BundleResult:
        _ = harness_registry
        calls.append(request)
        if request.agent and request.agent in missing_agents:
            raise FileNotFoundError(f"agent '{request.agent}' not found")
        if request.model_override == "terra":
            if request.literal_model:
                raise RuntimeError("terra is not an alias here")
            resolved_model = "gpt-5.4"
        else:
            resolved_model = request.model_override or "gpt-5.3"
        if resolved_model == "gpt-5.4":
            pieces = (_TERRA_MODEL, _TERRA_AGENT) if request.agent == "coder" else (_TERRA_MODEL,)
        else:
            pieces = (_LUNA_NEW,)
        return _fake_bundle(model=resolved_model, append_instructions=pieces)

    monkeypatch.setattr(bundle_adapter, "request_and_resolve", fake_request_and_resolve)

    # 1. Same model with recorded pieces: replays stored pieces, ignores config changes.
    calls.clear()
    policy = resolve_launch_policy(
        _continue_surface(
            tmp_path,
            snapshot=LaunchPolicySnapshot(
                model="gpt-5.3",
                harness="codex",
                agent="coder",
                model_selection_canonical_id="gpt-5.3",
                append_instructions=(_LUNA_OLD,),
            ),
            requested_model="gpt-5.3",
            literal_model=True,
        )
    )
    assert policy.append_instructions == (_LUNA_OLD,)
    assert len(calls) == 2  # agentless model resolution + single _with_current_bundle_rules call

    # 2. Changed model (-m terra): one Mars call with recorded agent resolves model + agent text.
    calls.clear()
    policy = resolve_launch_policy(
        _continue_surface(
            tmp_path,
            snapshot=LaunchPolicySnapshot(
                model="gpt-5.3",
                harness="codex",
                agent="coder",
                model_selection_canonical_id="gpt-5.3",
                append_instructions=(_LUNA_OLD,),
            ),
            requested_model="terra",
            selection_source="explicit_override",
            literal_model=False,
        )
    )
    assert policy.model == "gpt-5.4"
    assert policy.append_instructions == (_TERRA_MODEL, _TERRA_AGENT)
    assert len(calls) == 2
    assert calls[1].agent == "coder"
    assert calls[1].model_override == "terra"
    assert calls[1].literal_model is False

    # 3. Not recorded (append_instructions=None, e.g. older build): resolves on next continue.
    calls.clear()
    policy = resolve_launch_policy(
        _continue_surface(
            tmp_path,
            snapshot=LaunchPolicySnapshot(
                model="gpt-5.3",
                harness="codex",
                agent="coder",
                model_selection_canonical_id="gpt-5.3",
                append_instructions=None,
            ),
            requested_model="gpt-5.3",
            literal_model=True,
        )
    )
    assert policy.append_instructions == (_LUNA_NEW,)

    # 4. Agent gone on model change: warns and falls back to model's append_instructions.
    calls.clear()
    missing_agents.add("coder")
    policy = resolve_launch_policy(
        _continue_surface(
            tmp_path,
            snapshot=LaunchPolicySnapshot(
                model="gpt-5.3",
                harness="codex",
                agent="coder",
                model_selection_canonical_id="gpt-5.3",
                append_instructions=(_LUNA_OLD,),
            ),
            requested_model="terra",
            selection_source="explicit_override",
            literal_model=False,
        )
    )
    assert policy.append_instructions == (_TERRA_MODEL,)
    assert any(w.code == "project_tool_rules_agent" for w in policy.warnings)
    missing_agents.clear()

    # 5. Untracked session (--continue <uuid> -m terra): does not pass alias as literal_model.
    calls.clear()
    policy = resolve_launch_policy(
        _continue_surface(
            tmp_path,
            snapshot=None,
            requested_model="terra",
            selection_source="explicit_override",
            literal_model=False,
        )
    )
    assert policy.model == "gpt-5.4"
    assert policy.append_instructions == (_TERRA_MODEL,)

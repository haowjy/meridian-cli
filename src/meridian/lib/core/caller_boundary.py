from __future__ import annotations

import errno
import json
import os
from collections.abc import Iterable
from dataclasses import dataclass, replace
from typing import TYPE_CHECKING

from meridian.lib.core.permission_policy import (
    CONSTRAINED_SANDBOX_MODES,
    SANDBOX_MODE_WEAKNESS,
    EffectivePolicy,
    NetworkPolicy,
    SandboxMode,
    format_network_policy,
    network_policy_contains,
    network_policy_to_wire,
    parse_network_policy,
)
from meridian.lib.utils.json_shapes import loads_json_object

if TYPE_CHECKING:
    from meridian.lib.core.permission_policy import PermissionPolicy

CALLER_BOUNDARY_ENV = "_MERIDIAN_CALLER_BOUNDARY"
_UNSET_SANDBOX_GUIDE = (
    "https://github.com/haowjy/meridian-cli/blob/main/docs/upgrading.md"
    "#codex-children-can-run-spawn-done-and-rearm-in-their-sandbox"
)
SANDBOX_BLOCKED_SENTENCE = (
    "this command ran inside the session's sandbox, which blocks the connection. Only a "
    "command of its own (no `cd … &&`, no pipe, no `VAR=1` in front) leaves the sandbox: one "
    "that begins `meridian message` or `meridian inbox` in a primary session or one whose "
    "profile may spawn, and one that begins `meridian spawn` only in a session whose profile "
    "may spawn; `meridian session …` and `meridian machine …` stay inside it. A session "
    "started before Meridian 0.28 has no grant for `meridian message` or `meridian inbox`: "
    "restart it, or, if its profile may spawn, use "
    '`meridian spawn message <address> --message "…"`, which works through 0.28.x.'
)
"""What a failed connection is told when ``inside_launcher_sandbox()`` is true (the whole
error, kind ``sandboxed``) or ``None`` (appended to the error it had)."""

# A sandbox refuses a write with EROFS where it binds the filesystem read-only (Linux) and
# with EACCES or EPERM elsewhere.
SANDBOX_DENIAL_ERRNOS = frozenset({errno.EACCES, errno.EPERM, errno.EROFS})

_PID_NAMESPACE_PATH = "/proc/self/ns/pid"


def current_pid_namespace() -> str | None:
    """Return this process's PID-namespace identity when procfs exposes it."""

    try:
        return os.readlink(_PID_NAMESPACE_PATH)
    except OSError:
        return None


@dataclass(frozen=True)
class CallerBoundary:
    """Guardrail facts recorded by the process that launched a harness."""

    pid_namespace: str | None
    sandbox: SandboxMode
    network: NetworkPolicy | None
    has_spawn_capability: bool

    @classmethod
    def from_policy(
        cls,
        policy: PermissionPolicy,
        *,
        effective: EffectivePolicy,
        pid_namespace: str | None,
    ) -> CallerBoundary:
        """Take the boundary from what the caller's harness enforces for its policy."""

        return cls(
            pid_namespace=pid_namespace,
            sandbox=effective.sandbox,
            network=(effective.network if effective.sandbox in CONSTRAINED_SANDBOX_MODES else None),
            has_spawn_capability=policy.has_spawn_capability,
        )

    @property
    def is_floored(self) -> bool:
        """Whether Meridian projected the sandbox this command escapes."""

        return self.sandbox in CONSTRAINED_SANDBOX_MODES

    def to_env_value(self) -> str:
        """Serialize the complete launcher-owned record deterministically."""

        payload: dict[str, object] = {
            "pid_namespace": self.pid_namespace,
            "sandbox": self.sandbox,
            "spawn": self.has_spawn_capability,
        }
        if self.network is not None:
            payload["network"] = network_policy_to_wire(self.network)
        return json.dumps(
            payload,
            separators=(",", ":"),
            sort_keys=True,
        )

    @classmethod
    def from_env_value(cls, raw: str) -> CallerBoundary:
        """Parse known launcher facts while tolerating fields from newer builds."""

        payload = loads_json_object(raw)
        if payload is None:
            raise ValueError("Child spawn refused: caller boundary is invalid.")
        if "pid_namespace" not in payload or "sandbox" not in payload:
            raise ValueError("Child spawn refused: caller boundary is invalid.")
        pid_namespace = payload.get("pid_namespace")
        sandbox = payload.get("sandbox")
        network = payload.get("network")
        spawn = payload.get("spawn", False)
        if (
            (pid_namespace is not None and not isinstance(pid_namespace, str))
            or not isinstance(sandbox, str)
            or not isinstance(spawn, bool)
            or sandbox not in SANDBOX_MODE_WEAKNESS
        ):
            raise ValueError("Child spawn refused: caller boundary is invalid.")
        try:
            parsed_network = parse_network_policy(network)
        except ValueError as error:
            raise ValueError("Child spawn refused: caller boundary is invalid.") from error
        return cls(
            pid_namespace=pid_namespace,
            sandbox=sandbox,
            network=parsed_network,
            has_spawn_capability=spawn,
        )


def boundary_from_caller(value: str) -> str:
    """A calling machine's boundary as this machine sets it (``env_registry`` caller limit)."""

    try:
        parsed = CallerBoundary.from_env_value(value)
    except ValueError:
        raise ValueError("its caller boundary can't be read") from None
    # The caller's PID namespace means nothing here. This side's is the command's, which runs
    # outside the caller's sandbox; with none, a floored boundary would read as "can't tell"
    # (`inside_launcher_sandbox`) and every message or inbox error would blame the sandbox.
    return replace(parsed, pid_namespace=current_pid_namespace()).to_env_value()


def _sandbox_remedy(boundary: CallerBoundary) -> str:
    """Why a command stayed inside this session's sandbox, and what lets it out."""

    if boundary.sandbox == "default":
        return (
            "The agent profile sets no `sandbox:`, so the harness runs its own default "
            "sandbox and Meridian lets no command out of it but `meridian spawn done` and "
            "`meridian spawn rearm`. To run `meridian spawn` and other Meridian commands "
            f"here, set `sandbox:` in the agent profile (see {_UNSET_SANDBOX_GUIDE})."
        )
    if not boundary.has_spawn_capability:
        return (
            "This session's profile may not spawn, so `meridian spawn` has no way out of "
            "its sandbox."
        )
    return (
        "Only a command of its own leaves the sandbox: run `meridian spawn` as a standalone "
        "shell command, with no `cd ... &&`, pipes, `$()`, or `VAR=1` prefix."
    )


def _recorded_sandbox() -> CallerBoundary | None:
    """The launcher's boundary when this process may be inside a sandbox it recorded.

    Unlike ``inside_launcher_sandbox``, an unset sandbox counts: the harness may run one
    of its own (Codex does, read-only).
    """

    raw = os.environ.get(CALLER_BOUNDARY_ENV)
    if raw is None:
        return None
    try:
        boundary = CallerBoundary.from_env_value(raw)
    except ValueError:
        return None
    if boundary.sandbox == "danger-full-access":
        return None
    namespace = current_pid_namespace()
    if boundary.pid_namespace is not None and namespace == boundary.pid_namespace:
        return None
    return boundary


class SandboxedStateWriteError(PermissionError):
    """Meridian's own state refused a write inside the session's sandbox; says why."""

    def __init__(self, error: OSError, boundary: CallerBoundary) -> None:
        super().__init__(error.errno, error.strerror, error.filename)
        self.message = (
            f"Meridian can't write its state from inside this session's sandbox ({error}). "
            f"{_sandbox_remedy(boundary)}"
        )

    def __str__(self) -> str:
        return self.message


def sandboxed_state_write_error(error: OSError) -> SandboxedStateWriteError | None:
    """The explained error for a state write a recorded sandbox refused, else ``None``."""

    if error.errno not in SANDBOX_DENIAL_ERRNOS:
        return None
    boundary = _recorded_sandbox()
    return None if boundary is None else SandboxedStateWriteError(error, boundary)


def inside_launcher_sandbox() -> bool | None:
    """Whether this process runs inside the sandbox its launching session recorded.

    ``True`` when the launcher recorded a constrained sandbox and this process is in
    another PID namespace (the test ``meridian spawn`` makes); ``None`` when a
    constrained sandbox was recorded and the namespaces can't be compared (macOS);
    ``False`` otherwise.
    """

    raw = os.environ.get(CALLER_BOUNDARY_ENV)
    if raw is None:
        return False
    try:
        boundary = CallerBoundary.from_env_value(raw)
    except ValueError:
        return False
    if not boundary.is_floored:
        return False
    namespace = current_pid_namespace()
    if boundary.pid_namespace is None or namespace is None:
        return None
    return namespace != boundary.pid_namespace


@dataclass(frozen=True)
class CallerBoundaryCheck:
    """One caller-boundary check split around child policy resolution."""

    caller: CallerBoundary | None

    @classmethod
    def from_environment(
        cls,
        *,
        dry_run: bool,
        passthrough_args: Iterable[str] = (),
    ) -> CallerBoundaryCheck:
        """Check launcher facts before operation-specific state access."""

        raw_boundary = os.environ.get(CALLER_BOUNDARY_ENV)
        if raw_boundary is None:
            return cls(caller=None)
        caller = CallerBoundary.from_env_value(raw_boundary)
        if not dry_run and caller.pid_namespace:
            namespace = current_pid_namespace()
            if namespace is not None and namespace != caller.pid_namespace:
                raise ValueError(
                    "Cannot launch a child spawn from inside this session's sandbox. "
                    f"{_sandbox_remedy(caller)}"
                )
        if not caller.is_floored:
            return cls(caller=None)
        if not caller.has_spawn_capability:
            raise ValueError("Child spawn refused: caller profile has no spawn capability.")
        check = cls(caller=caller)
        check.enforce_passthrough_args(passthrough_args)
        return check

    def enforce_passthrough_args(self, passthrough_args: Iterable[str]) -> None:
        """Reject native argv that could override Meridian's resolved policy."""

        if self.caller is not None and any(True for _ in passthrough_args):
            raise ValueError(
                "Child spawn refused: harness passthrough arguments can override the "
                "unsandboxed child policy."
            )

    def enforce(
        self,
        child: EffectivePolicy,
        *,
        requested_sandbox: SandboxMode,
        harness: str,
    ) -> None:
        """Refuse a child whose harness-enforced policy is weaker than the caller's floor."""

        caller = self.caller
        if caller is None:
            return
        if SANDBOX_MODE_WEAKNESS[child.sandbox] > SANDBOX_MODE_WEAKNESS[caller.sandbox]:
            note = (
                f" Harness '{harness}' runs sandbox '{requested_sandbox}' as "
                f"'{child.sandbox}'; route the child to a harness that enforces it."
                if SANDBOX_MODE_WEAKNESS[child.sandbox] > SANDBOX_MODE_WEAKNESS[requested_sandbox]
                else ""
            )
            raise ValueError(
                f"Child spawn refused: sandbox '{child.sandbox}' is weaker than "
                f"caller floor '{caller.sandbox}'.{note}"
            )
        if caller.network is not None and not network_policy_contains(
            caller.network, child.network
        ):
            raise ValueError(
                "Child spawn refused: effective network "
                f"'{format_network_policy(child.network)}' is not contained by caller floor "
                f"'{format_network_policy(caller.network)}'; narrow the child's allowed "
                "hosts, preserve the caller's denied hosts, or widen the caller policy."
            )


__all__ = [
    "CALLER_BOUNDARY_ENV",
    "SANDBOX_BLOCKED_SENTENCE",
    "CallerBoundary",
    "CallerBoundaryCheck",
    "SandboxedStateWriteError",
    "boundary_from_caller",
    "current_pid_namespace",
    "inside_launcher_sandbox",
    "sandboxed_state_write_error",
]

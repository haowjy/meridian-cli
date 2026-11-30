from __future__ import annotations

import ctypes
import errno
import functools
import json
import os
import sys
from collections.abc import Iterable, Mapping
from dataclasses import dataclass, replace
from pathlib import Path

from meridian.lib.core.permission_policy import (
    CONSTRAINED_SANDBOX_MODES,
    OUTSIDE_SANDBOX_COMMANDS,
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

CALLER_BOUNDARY_ENV = "_MERIDIAN_CALLER_BOUNDARY"

_ESCAPING = [f"`{command.command}`" for command in OUTSIDE_SANDBOX_COMMANDS]
_ESCAPING_OR = f"{', '.join(_ESCAPING[:-1])} or {_ESCAPING[-1]}"
_STANDALONE = "as a command of its own, with no `cd ... &&`, pipes, `$()`, or `VAR=1` prefix"

# Where Meridian lets the escaping commands out: Codex's rules files, and Claude's user
# settings (a launch whose profile was granted them also excludes them itself).
_ESCAPE_GRANTS = (
    "on Codex once Meridian has written its rules files, and on Claude once Meridian has "
    "added its entries to Claude's user settings"
)

SANDBOX_BLOCKED_SENTENCE = (
    "this command ran inside the session's sandbox, which blocks the connection. Only a "
    "command of its own (no `cd … &&`, no pipe, no `VAR=1` in front) that begins "
    f"{_ESCAPING_OR} leaves the sandbox, {_ESCAPE_GRANTS}. Every other Meridian command "
    "stays inside it."
)
"""What a failed connection is told when ``inside_launcher_sandbox()`` is true (the whole
error, kind ``sandboxed``) or ``None`` (appended to the error it had)."""

# A sandbox refuses a write with EROFS where it binds the filesystem read-only (Linux) and
# with EACCES or EPERM elsewhere.
SANDBOX_DENIAL_ERRNOS = frozenset({errno.EACCES, errno.EPERM, errno.EROFS})

_PID_NAMESPACE_PATH = "/proc/self/ns/pid"


@functools.cache
def _seatbelt_identity() -> str | None:
    """Whether Seatbelt confines this process (macOS), as an identity to compare."""

    # ``sandbox_check`` is libSystem's private but long-stable query; with no operation it
    # answers whether the process runs under any sandbox profile.
    try:
        check = ctypes.CDLL("/usr/lib/libSystem.dylib").sandbox_check
    except (OSError, AttributeError):
        return None
    check.restype = ctypes.c_int
    check.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
    confined = check(os.getpid(), None, 0)
    return f"seatbelt:{confined}" if confined in (0, 1) else None


def sandbox_identity() -> str | None:
    """This process's sandbox identity, ``None`` where it can't be read.

    The PID namespace where procfs exposes it (Linux), else whether Seatbelt confines the
    process (macOS). A command inside the session's sandbox differs from the launcher; one a
    harness let out matches it.
    """

    try:
        return os.readlink(_PID_NAMESPACE_PATH)
    except OSError:
        pass
    return _seatbelt_identity() if sys.platform == "darwin" else None


@dataclass(frozen=True)
class CallerBoundary:
    """Guardrail facts recorded by the process that launched a harness."""

    # The launcher's ``sandbox_identity()``, under the record key older builds read.
    pid_namespace: str | None
    sandbox: SandboxMode
    network: NetworkPolicy | None
    # Whether the launch may start children; ``None`` in a record an older build wrote without
    # it, which is not refused.
    has_spawn_capability: bool | None
    # ``None`` in a record an older build wrote: its ``spawn`` said only whether the profile
    # could spawn, so only the floored check it already had applies to it.
    primary: bool | None

    @classmethod
    def from_floor(
        cls,
        floor: EffectivePolicy,
        *,
        pid_namespace: str | None,
        may_spawn: bool,
        primary: bool,
    ) -> CallerBoundary:
        """Take the boundary from the floor the caller's harness holds its children to."""

        return cls(
            pid_namespace=pid_namespace,
            sandbox=floor.sandbox,
            network=(floor.network if floor.sandbox in CONSTRAINED_SANDBOX_MODES else None),
            has_spawn_capability=may_spawn,
            primary=primary,
        )

    @property
    def refuses_spawning(self) -> bool:
        """Whether the commands granted only with spawn capability are refused here."""

        return self.has_spawn_capability is False and (self.primary is not None or self.is_floored)

    @property
    def is_floored(self) -> bool:
        """Whether Meridian projected the sandbox this command escapes."""

        return self.sandbox in CONSTRAINED_SANDBOX_MODES

    def to_env_value(self) -> str:
        """Serialize the complete launcher-owned record deterministically."""

        payload: dict[str, object] = {
            "pid_namespace": self.pid_namespace,
            "primary": self.primary,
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
        spawn = payload.get("spawn")
        primary = payload.get("primary")
        if (
            (pid_namespace is not None and not isinstance(pid_namespace, str))
            or not isinstance(sandbox, str)
            or (spawn is not None and not isinstance(spawn, bool))
            or (primary is not None and not isinstance(primary, bool))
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
            primary=primary,
        )


def boundary_from_caller(value: str) -> str:
    """A calling machine's boundary as this machine sets it (``env_registry`` caller limit)."""

    try:
        parsed = CallerBoundary.from_env_value(value)
    except ValueError:
        raise ValueError("its caller boundary can't be read") from None
    # The caller's sandbox identity means nothing here. This side's is the command's, which
    # runs outside the caller's sandbox; with none, a floored boundary would read as "can't
    # tell" (`inside_launcher_sandbox`) and every message or inbox error would blame the sandbox.
    return replace(parsed, pid_namespace=sandbox_identity()).to_env_value()


_SPAWN_REMEDY = (
    f"Run `meridian spawn` {_STANDALONE}: only then does it leave the sandbox, {_ESCAPE_GRANTS}."
)


def _state_write_remedy(boundary: CallerBoundary) -> str:
    """What a Meridian command whose state write the session's sandbox refused can do."""

    if boundary.refuses_spawning and not boundary.primary:
        escaping = (
            "Only `meridian spawn done` and `meridian spawn rearm` leave the sandbox for a "
            f"session whose profile may not spawn, run {_STANDALONE}, {_ESCAPE_GRANTS}."
        )
    else:
        escaping = (
            f"Only a command that begins {_ESCAPING_OR} leaves the sandbox, run {_STANDALONE}, "
            f"{_ESCAPE_GRANTS}."
        )
    return (
        f"{escaping} Every other Meridian command that writes its state, such as "
        "`meridian work done`, can't run from inside the sandbox: run it from a terminal, or "
        "ask the session that started this one to run it."
    )


def launcher_boundary() -> CallerBoundary | None:
    """The record of the Meridian launch this process runs in; ``None`` with none or an
    unreadable one."""

    raw = os.environ.get(CALLER_BOUNDARY_ENV)
    if raw is None:
        return None
    try:
        return CallerBoundary.from_env_value(raw)
    except ValueError:
        return None


def spawn_refusal_text(command: str) -> str:
    """What a session that may not spawn is told when it runs *command*."""

    return (
        f"`{command}` refused: this session's agent profile may not spawn, and only a session "
        "that may spawn can run it. Run it from a terminal or a session whose profile may spawn."
    )


def _recorded_sandbox() -> CallerBoundary | None:
    """The launcher's boundary when this process may be inside a sandbox it recorded.

    Unlike ``inside_launcher_sandbox``, an unset sandbox counts: the harness may run one
    of its own (Claude does when its settings enable one).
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
    namespace = sandbox_identity()
    if boundary.pid_namespace is not None and namespace == boundary.pid_namespace:
        return None
    return boundary


def sandboxed_state_write_text(error: OSError, *, state_root: Path) -> str | None:
    """What a command is told when the session's sandbox refused a write to Meridian's state.

    ``None`` unless *error* is a sandbox's denial of a path under *state_root* and this
    process may be inside the sandbox its launcher recorded.
    """

    if error.errno not in SANDBOX_DENIAL_ERRNOS or not isinstance(error.filename, str):
        return None
    if not Path(error.filename).is_relative_to(state_root):
        return None
    boundary = _recorded_sandbox()
    if boundary is None:
        return None
    return (
        f"Meridian can't write its state from inside this session's sandbox ({error}). "
        f"{_state_write_remedy(boundary)}"
    )


def inside_launcher_sandbox() -> bool | None:
    """Whether this process runs inside the sandbox its launching session recorded.

    ``True`` when the launcher recorded a constrained sandbox and this process's sandbox
    identity differs from the one it recorded (the test ``meridian spawn`` makes); ``None``
    when a constrained sandbox was recorded and either identity is missing (an older build,
    or a platform where neither a PID namespace nor Seatbelt can be read); ``False``
    otherwise.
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
    namespace = sandbox_identity()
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
        # Before the sandbox check: leaving the sandbox wouldn't help this caller.
        if caller.refuses_spawning:
            raise ValueError(spawn_refusal_text("meridian spawn"))
        if not dry_run and caller.pid_namespace:
            namespace = sandbox_identity()
            if namespace is not None and namespace != caller.pid_namespace:
                raise ValueError(
                    "Cannot launch a child spawn from inside this session's sandbox. "
                    + _SPAWN_REMEDY
                )
        if not caller.is_floored:
            return cls(caller=None)
        check = cls(caller=caller)
        check.enforce_passthrough_args(passthrough_args)
        return check

    @classmethod
    def recorded(cls, env: Mapping[str, str]) -> CallerBoundaryCheck:
        """The floor the launcher recorded in *env*, with no check of its own."""

        raw_boundary = env.get(CALLER_BOUNDARY_ENV)
        if raw_boundary is None:
            return cls(caller=None)
        caller = CallerBoundary.from_env_value(raw_boundary)
        return cls(caller=caller if caller.is_floored else None)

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
            if SANDBOX_MODE_WEAKNESS[child.sandbox] > SANDBOX_MODE_WEAKNESS[requested_sandbox]:
                note = (
                    f" Harness '{harness}' runs sandbox '{requested_sandbox}' as "
                    f"'{child.sandbox}'; route the child to a harness that enforces it."
                )
            elif child.sandbox == "default":
                note = (
                    " The child sets no sandbox, so its harness chooses one; set "
                    f"`sandbox: {caller.sandbox}` in its profile. For `meridian spawn`, "
                    f"you can also pass `--sandbox {caller.sandbox}`."
                )
            else:
                note = ""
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
    "boundary_from_caller",
    "inside_launcher_sandbox",
    "launcher_boundary",
    "sandbox_identity",
    "sandboxed_state_write_text",
    "spawn_refusal_text",
]

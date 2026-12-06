"""Argv normalization helpers for optional-value session-initiation flags."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass

from meridian.lib.core.types import SpawnId
from meridian.lib.state.caller import caller_spawn_id

SELF_FORK_REF_SENTINEL = "__SELF__"
SYNTHETIC_VALUE_TOKENS: frozenset[str] = frozenset({SELF_FORK_REF_SENTINEL})
_FORK_FRESH_NOTE = "Using --fork-fresh because -a, -m, or --skills was set."
FORK_INFERENCE_ERROR = (
    "Cannot infer --fork target: not inside a Meridian-managed session, or -C targets "
    "another project. Pass --fork REF explicitly."
)
FROM_INFERENCE_ERROR = (
    "Cannot infer --from target: not inside a Meridian-managed session, or -C targets "
    "another project. Pass --from REF explicitly."
)
_FORK_FRESH_CONFLICT = "Cannot combine --fork with --fork-fresh."
_FORK_CONTINUE_CONFLICT = "Cannot combine --fork with --continue."
_FORK_FRESH_CONTINUE_CONFLICT = "Cannot combine --fork-fresh with --continue."
_FROM_CONTINUE_CONFLICT = "Cannot combine --from with --continue."
_FORK_FROM_CONFLICT = "Cannot combine --fork with --from (MVP limitation)."
_FORK_FRESH_FROM_CONFLICT = "Cannot combine --fork-fresh with --from (MVP limitation)."
_OPTIONAL_VALUE_FLAGS = ("--fork", "--fork-fresh", "--from")


@dataclass(frozen=True)
class ForkModeResolution:
    """Result of resolving and validating fork/continue/from interactions."""

    fork_ref: str | None
    fork_fresh_ref: str | None
    is_fresh: bool
    resolved_context_from: tuple[str, ...]
    note: str | None = None


def canonicalize_argv(argv: Sequence[str]) -> list[str]:
    """Return the single canonical argv shape used by startup and dispatch."""

    from meridian.cli.bootstrap import first_positional_token

    if first_positional_token(argv) == "mars":
        return list(argv)

    bare_continue_index: int | None = None
    for index, token in enumerate(argv):
        if token == "--":
            break
        if token == "--continue=":
            bare_continue_index = index
            break
        if token != "--continue":
            continue
        has_value = index + 1 < len(argv) and not argv[index + 1].startswith("-")
        if not has_value:
            bare_continue_index = index
            break

    if bare_continue_index is not None:
        remaining = list(argv)
        remaining.pop(bare_continue_index)
        if first_positional_token(argv[:bare_continue_index]) is None:
            return ["session", "browse", *normalize_optional_value_flags(remaining)]

    return normalize_session_log_tail(normalize_message_stdin(normalize_optional_value_flags(argv)))


def normalize_message_stdin(argv: Sequence[str]) -> list[str]:
    """Spell the message text ``-`` (read stdin) as ``--message=-``, whether it is the bare
    argument or follows ``--message``.

    Cyclopts reads a bare ``-`` as an unknown option. Only ``message`` takes it.
    """

    from meridian.cli.bootstrap import iter_positional_tokens
    from meridian.lib.cli_args import TOP_LEVEL_VALUE_FLAGS

    command = [token for _, token in iter_positional_tokens(argv)][:2]
    if command[:1] != ["message"]:
        return list(argv)
    stop = argv.index("--") if "--" in argv else len(argv)
    normalized = list(argv)
    for index in range(stop):
        if normalized[index] != "-":
            continue
        before = normalized[index - 1] if index else None
        if before == "--message":
            normalized[index - 1 : index + 1] = ["--message=-"]
            break
        if before not in TOP_LEVEL_VALUE_FLAGS:
            normalized[index] = "--message=-"
            break
    return normalized


def normalize_session_log_tail(argv: Sequence[str]) -> list[str]:
    """Spell ``session log``'s bare ``--tail`` as ``--tail=<default page size>``.

    Cyclopts can't stop an optional value at the first token that isn't a number, so
    ``--tail REF`` would read REF as the count. ``--tail`` followed by an integer keeps it.
    """

    from meridian.cli.bootstrap import iter_positional_tokens

    command = [token for _, token in iter_positional_tokens(argv)][:2]
    if command != ["session", "log"]:
        return list(argv)
    from meridian.lib.ops.session_render import DEFAULT_PAGE_ENTRIES

    stop = argv.index("--") if "--" in argv else len(argv)
    normalized = list(argv)
    for index in range(stop):
        following = argv[index + 1] if index + 1 < stop else ""
        if argv[index] == "--tail" and not following.lstrip("-").isdigit():
            normalized[index] = f"--tail={DEFAULT_PAGE_ENTRIES}"
    return normalized


def normalize_optional_value_flags(argv: Sequence[str]) -> list[str]:
    """Normalize optional-value flags so Cyclopts always sees a value token.

    Bare ``--fork``, ``--fork-fresh``, and ``--from`` are normalized to use
    ``SELF_FORK_REF_SENTINEL`` as an explicit value. ``--fork=value`` and
    ``--fork-fresh=value``/``--from=value`` are also normalized to separate
    flag/value tokens.
    """

    normalized: list[str] = []
    index = 0
    while index < len(argv):
        token = argv[index]
        if token == "--":
            normalized.extend(argv[index:])
            break

        for flag in _OPTIONAL_VALUE_FLAGS:
            if token.startswith(f"{flag}="):
                value = token[len(flag) + 1 :]
                normalized.extend((flag, value if value else SELF_FORK_REF_SENTINEL))
                break
        else:
            if token in _OPTIONAL_VALUE_FLAGS:
                next_is_value = (
                    index + 1 < len(argv)
                    and argv[index + 1] != "--"
                    and not argv[index + 1].startswith("-")
                )
                normalized.append(token)
                if not next_is_value:
                    normalized.append(SELF_FORK_REF_SENTINEL)
                index += 1
                continue

            normalized.append(token)
            index += 1
            continue

        index += 1

    return normalized


def _caller_set_aside() -> SpawnId | None:
    """The caller ``-C`` took out of the environment, when its ID means the same thing in
    the project ``-C`` names: a claimed one. A legacy ID would name another session there."""

    from meridian.cli.invocation import get_global_options
    from meridian.lib.state.machine_ids import claim_root

    caller = get_global_options().caller
    if caller is None or caller.spawn_id is None or claim_root(caller.spawn_id) is None:
        return None
    return caller.spawn_id


def resolve_optional_ref(raw_ref: str | None, *, flag_name: str = "--fork") -> str | None:
    """Resolve normalized optional-value flag values from environment."""

    if raw_ref is None:
        return None
    normalized = raw_ref.strip()
    if not normalized:
        return None
    if normalized != SELF_FORK_REF_SENTINEL:
        return normalized

    spawn_id = caller_spawn_id() or (_caller_set_aside() if flag_name == "--from" else None)
    if spawn_id is None:
        if flag_name == "--fork":
            raise ValueError(FORK_INFERENCE_ERROR)
        if flag_name == "--from":
            raise ValueError(FROM_INFERENCE_ERROR)
        raise ValueError(
            f"Cannot infer {flag_name} target: not inside a Meridian-managed session. "
            f"Pass {flag_name} REF explicitly."
        )
    return str(spawn_id)


def validate_fork_mode(
    *,
    fork_from: str | None,
    fork_fresh_from: str | None,
    continue_from: str | None,
    context_from: tuple[str, ...] | Sequence[str] = (),
    changes_identity: bool = False,
) -> ForkModeResolution:
    """Validate fork/continue/from mutual exclusions and resolve refs."""

    if fork_from is not None and fork_fresh_from is not None:
        raise ValueError(_FORK_FRESH_CONFLICT)
    if fork_from is not None and continue_from is not None:
        raise ValueError(_FORK_CONTINUE_CONFLICT)
    if fork_fresh_from is not None and continue_from is not None:
        raise ValueError(_FORK_FRESH_CONTINUE_CONFLICT)
    if context_from and continue_from is not None:
        raise ValueError(_FROM_CONTINUE_CONFLICT)

    if fork_from is not None and context_from:
        raise ValueError(_FORK_FROM_CONFLICT)
    if fork_fresh_from is not None and context_from:
        raise ValueError(_FORK_FRESH_FROM_CONFLICT)

    resolved_context_from = (
        tuple(resolve_optional_ref(ref, flag_name="--from") or ref for ref in context_from)
        if context_from
        else ()
    )
    resolved_fork = resolve_optional_ref(fork_from, flag_name="--fork")
    resolved_fork_fresh = resolve_optional_ref(fork_fresh_from, flag_name="--fork-fresh")
    note = None
    if resolved_fork is not None and changes_identity:
        resolved_fork, resolved_fork_fresh = None, resolved_fork
        note = _FORK_FRESH_NOTE
    return ForkModeResolution(
        fork_ref=resolved_fork,
        fork_fresh_ref=resolved_fork_fresh,
        is_fresh=resolved_fork_fresh is not None,
        resolved_context_from=resolved_context_from,
        note=note,
    )

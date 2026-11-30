"""``meridian machine``: save the machines this one can reach, and name this one."""

from __future__ import annotations

import json
import shutil
from typing import Annotated, Never

from cyclopts import Parameter

from meridian.cli.app_tree import machine_app
from meridian.cli.invocation import get_global_options
from meridian.cli.machine_add import add_machine_command
from meridian.cli.machine_forward import fail
from meridian.cli.machine_run import run_machine_call
from meridian.lib.core.refs import is_machine_name
from meridian.lib.core.types import HarnessId
from meridian.lib.machines.ask import call_failure
from meridian.lib.machines.call import READ_LIMIT_SECONDS, Buffered, MachineRequest, call_machine
from meridian.lib.machines.caller import MachineCaller, build_machine_caller
from meridian.lib.machines.discover import forget_cache
from meridian.lib.machines.resolve import MachineError, this_machine
from meridian.lib.machines.results import Answered
from meridian.lib.state.machine_identity import (
    MachineIdentity,
    MachineIdentityError,
    rename_machine,
)
from meridian.lib.state.saved_machines import (
    SavedMachine,
    SavedMachinesError,
    read_saved_machines,
    remove_machine,
    update_saved_machines,
)
from meridian.lib.utils.json_shapes import json_object


def _fail(text: str, kind: str = "failed") -> Never:
    fail(None, kind, text)


def _print(document: dict[str, object], text: str) -> None:
    """One object under ``--json`` (the shapes are in the group's help), else *text*."""

    if get_global_options().output.format == "json":
        print(json.dumps(document, separators=(",", ":"), sort_keys=True))
    else:
        print(text)


def _row(machine: SavedMachine) -> dict[str, object]:
    return {"name": machine.name, "ssh": machine.ssh, "id": machine.id, "was": list(machine.was)}


def _identity(here: MachineIdentity) -> dict[str, object]:
    return {"name": here.name, "id": here.id, "was": list(here.was)}


def _not_saved(name: str) -> Never:
    _fail(
        f"no machine is saved as `{name}`; `meridian machine list` shows the saved ones",
        "not_found",
    )


@machine_app.command(name="add")
def machine_add(
    target: Annotated[
        str,
        Parameter(
            show_default=False,
            help="A Host from ~/.ssh/config, user@host, or ssh://user@host:port.",
        ),
    ],
) -> None:
    """Save a machine: check it can take a call, offer to install or upgrade Meridian there,
    and offer to save this machine there too, so its sessions can reply. The questions are
    asked in a terminal only; `--yes` answers each with its default. With `--json` it prints
    the saved machine, `{"name", "ssh", "id", "was"}`, and what it has to say goes to stderr."""

    saved = add_machine_command(target)
    if get_global_options().output.format == "json":
        print(json.dumps(_row(saved), separators=(",", ":"), sort_keys=True))


@machine_app.command(name="list")
def machine_list() -> None:
    """Print the saved machines: name, SSH target, ID and former names. With `--json`:
    `{"machines": [{"name", "ssh", "id", "was"}]}`."""

    try:
        machines = read_saved_machines()
    except SavedMachinesError as exc:
        _fail(str(exc))
    width = max((len(m.name) for m in machines), default=0)
    lines = [
        f"{m.name:<{width}}  {m.ssh}  {m.id}" + (f"  (was {', '.join(m.was)})" if m.was else "")
        for m in machines
    ]
    _print(
        {"machines": [_row(m) for m in machines]},
        "\n".join(lines) or "No machines saved. `meridian machine add <ssh target>` saves one.",
    )


@machine_app.command(name="remove")
def machine_remove(
    name: Annotated[str, Parameter(show_default=False, help="A saved machine's name.")],
) -> None:
    """Forget a saved machine and its cache. Nothing changes on that machine. With `--json`
    it prints the machine it forgot: `{"name", "ssh", "id", "was"}`."""

    def edit(entries: list[SavedMachine], raw: list[object]) -> SavedMachine | None:
        found = next((entry for entry in entries if entry.name == name), None)
        if found is not None:
            remove_machine(raw, name)
        return found

    try:
        removed = update_saved_machines(edit)
    except (SavedMachinesError, OSError) as exc:
        _fail(str(exc))
    if removed is None:
        _not_saved(name)
    forget_cache(removed.id)
    _print(_row(removed), f"Removed `{name}`.")


@machine_app.command(name="status")
def machine_status(
    name: Annotated[
        str | None, Parameter(show_default=False, help="One saved machine; default: all.")
    ] = None,
) -> None:
    """Make one call to each named machine and print its name, version, which harnesses a
    command sent there finds on its PATH, and what failed. With `--json`: `{"machines":
    [{"name", "ok": true, "version", "harnesses": {"<harness>": true|false}} or {"name",
    "ok": false, "error": {"kind", "text"}}]}`; `harnesses` is absent for a machine whose
    Meridian is older. Exits 1 when any call failed."""

    try:
        machines = read_saved_machines()
    except SavedMachinesError as exc:
        _fail(str(exc))
    chosen = [m for m in machines if name is None or m.name == name]
    if name is not None and not chosen:
        _not_saved(name)
    json_mode = get_global_options().output.format == "json"
    rows: list[dict[str, object]] = []
    for machine in chosen:
        result = call_machine(
            machine.ssh,
            MachineRequest(["machine", "name", "--format", "json"], _caller()),
            Buffered.for_seconds(READ_LIMIT_SECONDS),
            expect_id=machine.id,
            label=machine.name,
        )
        failure = call_failure(result, machine.name, effect="none", repeat=None)
        if failure is None:
            assert isinstance(result, Answered)
            row: dict[str, object] = {"name": machine.name, "ok": True, "version": result.version}
            line = f"{machine.name}  ok  meridian {result.version}"
            harnesses = _harnesses(result)
            if harnesses is not None:
                row["harnesses"] = harnesses
                found = [name for name, there in harnesses.items() if there]
                missing = [name for name, there in harnesses.items() if not there]
                line += f"  harnesses: {', '.join(found) or 'none'}"
                if missing:
                    line += f" (not on PATH: {', '.join(missing)})"
            rows.append(row)
        else:
            kind, text = failure
            rows.append({"name": machine.name, "ok": False, "error": {"kind": kind, "text": text}})
            line = f"{machine.name}  {kind}  {text}"
        if not json_mode:
            print(line)
    if json_mode:
        print(json.dumps({"machines": rows}, separators=(",", ":"), sort_keys=True))
    raise SystemExit(0 if all(row["ok"] for row in rows) else 1)


def _harnesses(answer: Answered) -> dict[str, bool] | None:
    """Which harnesses ``machine name --json`` there says it finds; ``None`` from an older
    Meridian or an answer that isn't one. The names are the other side's words: only a known
    harness is shown."""

    try:
        printed = json_object(json.loads(answer.stdout)) if answer.exit == 0 else None
    except ValueError:
        return None
    reported = json_object(printed.get("harnesses")) if printed is not None else None
    if reported is None:
        return None
    known = {harness.value for harness in HarnessId}
    return {
        name: there
        for name, there in sorted(reported.items())
        if name in known and isinstance(there, bool)
    }


def _caller() -> MachineCaller:
    try:
        return build_machine_caller(bare=True)
    except MachineError as exc:
        _fail(exc.text, exc.kind)


@machine_app.command(name="name")
def machine_name() -> None:
    """Print this machine's name, the one other machines write in front of an ID. With
    `--json`: `{"name", "id", "was", "harnesses"}`, the ID that never changes, the former
    names, and for each harness Meridian runs whether its program is on this command's PATH
    (`machine status` shows it for a command sent here)."""

    try:
        here = this_machine()
    except MachineError as exc:
        _fail(exc.text, exc.kind)
    if get_global_options().output.format != "json":
        print(here.name)
        return
    from meridian.lib.harness.registry import get_default_harness_registry

    programs = get_default_harness_registry().programs()
    harnesses = {
        harness.value: shutil.which(program) is not None for harness, program in programs.items()
    }
    _print({**_identity(here), "harnesses": harnesses}, here.name)


@machine_app.command(name="rename")
def machine_rename(
    new_name: Annotated[str, Parameter(show_default=False, help="[a-z][a-z0-9-]{0,62}")],
) -> None:
    """Rename this machine. Machines that saved it correct the name on their next call here, and
    a reference written with the old name still resolves. Refuses a name another saved machine
    has. With `--json` it prints `{"name", "id", "was"}` as they now are."""

    if not is_machine_name(new_name):
        _fail(
            f"`{new_name}` can't be a machine name: it must match [a-z][a-z0-9-]{{0,62}}, and "
            "not be `inbox` or look like a spawn or chat ID (p123, c123)",
            "usage",
        )
    try:
        here = this_machine()
        taken = next(
            (m for m in read_saved_machines() if m.name == new_name and m.id != here.id), None
        )
        if taken is not None:
            _fail(
                f"`{new_name}` is the name of a saved machine ({taken.ssh}); pick another",
                "refused",
            )
        from meridian.lib.machines.caller import machine_label

        label = machine_label()
        renamed = rename_machine(new_name)
    except (MachineError, SavedMachinesError, MachineIdentityError) as exc:
        _fail(str(exc))
    _print(_identity(renamed), f"Renamed {label} to `{renamed.name}`.")


@machine_app.command(name="run", show=False)
def machine_run(
    *,
    check: Annotated[
        bool, Parameter(name="--check", help="Print one fixed word and exit.")
    ] = False,
) -> None:
    """The receiving end of a call from another machine. Not typed by a person."""

    run_machine_call(check=check)


__all__ = []

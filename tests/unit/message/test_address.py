from pathlib import Path

import pytest

from meridian.lib.message.address import (
    AddressError,
    InboxAddress,
    PersonAddress,
    SessionAddress,
    parse_address,
)


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("p20417", SessionAddress("p20417")),
        ("c20417", SessionAddress("c20417")),
        ("@alice", PersonAddress("@alice")),
        ("@T123/1731600123.000200", PersonAddress("@T123/1731600123.000200")),
        ("inbox", InboxAddress()),
        # Which machine it names is `other_machine`'s answer, passed in as `machine`: none is
        # this one.
        ("some-machine/inbox", InboxAddress()),
    ],
)
def test_address_that_names_a_receiver(
    raw: str, expected: SessionAddress | PersonAddress | InboxAddress
) -> None:
    assert parse_address(raw) == expected


@pytest.mark.parametrize(
    ("raw", "kind"),
    [
        # A selector means a session, so it must never reach the people program.
        ("@latest", "usage"),
        ("@last-failed", "usage"),
        ("@last-completed", "usage"),
        ("@", "usage"),
        ("@a b", "usage"),
        ("@a\x00b", "usage"),
        ("@" + "x" * 256, "usage"),
        # Never guessed to be a person: a mistyped session ID must not end up in Slack.
        ("p12x", "usage"),
        ("native-session-uuid", "usage"),
        ("a/b/c", "usage"),
        ("some-machine/native-id", "usage"),
    ],
)
def test_address_that_is_refused_has_a_kind(raw: str, kind: str) -> None:
    with pytest.raises(AddressError) as refused:
        parse_address(raw)
    assert refused.value.kind == kind


def test_unknown_machine_and_third_machine_are_refused(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from meridian.lib.machines.call import Buffered, MachineRequest, call_machine
    from meridian.lib.machines.caller import MachineCaller
    from meridian.lib.machines.resolve import MachineError, other_machine
    from meridian.lib.machines.results import NotSent

    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    with pytest.raises(MachineError) as unknown:
        other_machine(["some-machine/c204"], option_machine=None)
    assert unknown.value.kind == "not_found"

    # Every call goes through `call_machine`, which refuses it before connecting.
    monkeypatch.setenv("_MERIDIAN_MACHINE_CALL", '{"machine":"far","machine_id":"0123456789ab"}')
    third = call_machine(
        "host",
        MachineRequest(["machine", "name"], MachineCaller("near", "a" * 12)),
        Buffered.for_seconds(30),
        expect_id="1" * 12,
    )
    assert isinstance(third, NotSent) and third.kind == "refused"


def test_machine_caller_refuses_a_session_id_with_the_wrong_shape() -> None:
    from meridian.lib.machines.caller import parse_machine_caller

    good = {"machine": "far", "machine_id": "0123456789ab", "spawn_id": "p12", "reply_id": "c12"}
    caller = parse_machine_caller(good)
    assert caller is not None and caller.reply_id == "c12"
    # Dropping the ID would leave a terminal of that machine, which may do more.
    assert parse_machine_caller({**good, "spawn_id": "p1; rm"}) is None
    assert parse_machine_caller({**good, "reply_id": "$(x)"}) is None
    assert parse_machine_caller({**good, "spawn_id": 12}) is None
    shaped = parse_machine_caller({**good, "project_root": "rel"})
    assert shaped is not None and shaped.project_root is None
    assert parse_machine_caller({**good, "machine_id": "xyz"}) is None


@pytest.mark.parametrize(
    ("given", "kept"),
    [
        ("mellow-hollow-brood", True),
        ("team/proj", True),
        ("/team/proj", False),
        ("team/proj/", False),
        ("team//proj", False),
        ("team/../proj", False),
        ("./proj", False),
        ("team/pr\noj", False),
        ("a" * 256, False),
    ],
)
def test_machine_caller_refuses_a_project_id_not_shaped_like_one(given: str, kept: bool) -> None:
    """Dropping it would file a session's message under no project, which every session sees."""

    from meridian.lib.machines.caller import MachineCaller, parse_machine_caller

    caller = parse_machine_caller(
        {"machine": "far", "machine_id": "0123456789ab", "project_id": given}
    )
    assert caller == (MachineCaller("far", "0123456789ab", project_id=given) if kept else None)

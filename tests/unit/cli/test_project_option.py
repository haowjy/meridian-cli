"""An option value that looks like a command is not dispatched as one."""

from meridian.cli.bootstrap import first_positional_token


def test_an_id_that_is_a_command_word_is_no_command() -> None:
    assert first_positional_token(["--project", "mars", "spawn", "list"]) == "spawn"

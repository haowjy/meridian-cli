from pathlib import Path

import pytest

from meridian.lib.harness.user_settings import (
    ListEntries,
    UserSettings,
    ensure_user_settings,
    read_object_entry,
    remove_object_entry,
    set_object_entry,
)


def test_user_settings_reads_and_creates_nested_entry(tmp_path: Path) -> None:
    path = tmp_path / "harness" / "settings.json"
    key = ("nested", "target")
    assert read_object_entry(path, key) == (False, None)
    assert not remove_object_entry(path, key)
    set_object_entry(path, key, None)
    assert read_object_entry(path, key) == (True, None)
    assert read_object_entry(path, ("nested", "other")) == (False, None)
    assert remove_object_entry(path, key)
    assert read_object_entry(path, ("nested",)) == (True, {})


def test_user_settings_edits_preserve_bom_crlf_and_comments(tmp_path: Path) -> None:
    path = tmp_path / "settings.json"
    original = (
        b'\xef\xbb\xbf{\r\n  "target": /* about the value */ false,\r\n'
        b'  "kept": 4 // about kept\r\n}\r\n'
    )
    path.write_bytes(original)
    set_object_entry(path, ("target",), True)
    assert path.read_bytes() == original.replace(b"false", b"true")
    set_object_entry(path, ("new",), 8)
    assert path.read_bytes() == original.replace(b"false", b"true").replace(
        b"4 // about kept\r\n", b'4, // about kept\r\n  "new": 8\r\n'
    )
    assert remove_object_entry(path, ("new",))
    assert path.read_bytes() == original.replace(b"false", b"true")


@pytest.mark.parametrize(
    ("original", "remaining"),
    [
        ('{"x": 1,"a": 2,"b": 3}', '{"a": 2,"b": 3}'),
        ('{"a": 2,"x": 1,"b": 3}', '{"a": 2,"b": 3}'),
        ('{"a": 2,"b": 3,"x": 1}', '{"a": 2,"b": 3}'),
        ('{"x": 1}', "{}"),
        ('{"x": 1,}', "{}"),
        ('{"a": 2,"x": 1 /* keep */,}', '{"a": 2, /* keep */}'),
        ('{"x": 1,"a": 2,"x": 3}', '{"a": 2}'),
    ],
)
def test_user_settings_removes_key_and_separator(
    tmp_path: Path, original: str, remaining: str
) -> None:
    path = tmp_path / "settings.json"
    path.write_text(original)
    assert remove_object_entry(path, ("x",))
    assert path.read_text() == remaining
    assert read_object_entry(path, ("x",)) == (False, None)
    assert not remove_object_entry(path, ("x",))


def test_user_settings_rejects_bad_jsonc_without_writing(tmp_path: Path) -> None:
    path = tmp_path / "settings.json"
    original = '{"a": true, /* unclosed'
    path.write_text(original)
    with pytest.raises(ValueError):
        read_object_entry(path, ("a",))
    with pytest.raises(ValueError, match=r"settings\.json: unterminated comment"):
        set_object_entry(path, ("a",), 4)
    with pytest.raises(ValueError):
        remove_object_entry(path, ("a",))
    assert path.read_text() == original


def test_user_settings_launch_append_keeps_comment_with_previous_rule(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "settings.json"
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "state"))
    path.write_text('{"allow": [\n  "old", // why old\n]}')
    assert not ensure_user_settings((UserSettings(path, (ListEntries(("allow",), ("new",)),)),))
    assert path.read_text() == '{"allow": [\n  "old", // why old\n  "new",\n]}'


@pytest.mark.parametrize("original", ["", " \r\n\t"])
def test_user_settings_sets_key_in_blank_file(tmp_path: Path, original: str) -> None:
    path = tmp_path / "settings.json"
    path.write_text(original)
    set_object_entry(path, ("target",), 42)
    assert read_object_entry(path, ("target",)) == (True, 42)

"""Exact Pi identity at the native filesystem boundary."""

from pathlib import Path

import pytest

from meridian.lib.harness.pi_identity import resolve_session_file


def test_exact_file_refuses_missing_ambiguous_and_replaced_header(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="native_transcript_missing"):
        resolve_session_file(tmp_path, "chosen-id")
    first = tmp_path / "1_chosen-id.jsonl"
    first.write_text('{"type":"session","id":"replacement"}\n')
    with pytest.raises(ValueError, match="entry_mismatch"):
        resolve_session_file(tmp_path, "chosen-id")
    first.write_text('{"type":"session","id":"chosen-id"}\n')
    assert resolve_session_file(tmp_path, "chosen-id") == first
    (tmp_path / "2_chosen-id.jsonl").write_text(first.read_text())
    with pytest.raises(ValueError, match="ambiguous_native_file"):
        resolve_session_file(tmp_path, "chosen-id")


@pytest.mark.parametrize("header", ["", "torn", "[]", '{"type":"session"}'])
def test_exact_read_refuses_unreadable_header(tmp_path: Path, header: str) -> None:
    (tmp_path / "1_unreadable-id.jsonl").write_text(header)
    with pytest.raises(ValueError, match="native_transcript_missing"):
        resolve_session_file(tmp_path, "unreadable-id")

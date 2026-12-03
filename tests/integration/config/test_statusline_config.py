from pathlib import Path

import pytest
from pydantic import ValidationError

from meridian.lib.config.models import MeridianConfig, StatuslineConfig
from meridian.lib.statusline.config_store import save_statusline_segments
from meridian.lib.statusline.fast_config import DEFAULT_SEGMENTS, load_fast_statusline_config


def test_statusline_config_round_trip_preserves_unrelated_text(tmp_path: Path) -> None:
    path = tmp_path / "config.toml"
    original = (
        '# user config\n[statusline]\nsegments = ["model"] # layout\n'
        'other = "keep"\n\n[defaults]\nmax_depth=3 # original formatting\n'
    )
    path.write_text(original)
    assert save_statusline_segments(("branch", "model"), user_home=tmp_path) == path
    expected = original.replace('["model"]', '["branch", "model"]')
    assert path.read_text() == expected
    assert load_fast_statusline_config(tmp_path).segments == ("branch", "model")
    with pytest.raises(ValueError, match="Unknown statusline segment"):
        save_statusline_segments(("typo",), user_home=tmp_path)
    assert path.read_text() == expected


def test_statusline_config_fast_reader_tolerates_user_edits(tmp_path: Path) -> None:
    path = tmp_path / "config.toml"
    assert load_fast_statusline_config(tmp_path).segments == DEFAULT_SEGMENTS
    for broken in ("[statusline", "[statusline]\nsegments = 2", '[statusline]\nsegments = ["bad"]'):
        path.write_text(broken)
        assert load_fast_statusline_config(tmp_path).segments == DEFAULT_SEGMENTS
    path.write_text('[statusline]\nsegments = ["model", "unknown", "branch"]')
    assert load_fast_statusline_config(tmp_path).segments == ("model", "branch")
    path.write_text("[statusline]\nsegments = []")
    assert load_fast_statusline_config(tmp_path).segments == ()


def test_statusline_config_model_validates_segment_names() -> None:
    assert MeridianConfig().statusline.segments == DEFAULT_SEGMENTS
    assert StatuslineConfig.model_validate({"segments": ["cwd", "branch"]}).segments == (
        "cwd",
        "branch",
    )
    with pytest.raises(ValidationError, match="Unknown statusline segment"):
        StatuslineConfig(segments=("typo",))

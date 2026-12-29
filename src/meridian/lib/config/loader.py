import os
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, Protocol, cast

from pydantic import BaseModel, ConfigDict, ValidationError

from meridian.docs_location import doc_ref
from meridian.lib.config.catalog import build_option_catalog
from meridian.lib.config.dynamic_sections import (
    DYNAMIC_SECTION_DESCRIPTORS,
    DynamicConfigSections,
    merge_dynamic_sections,
    merge_nested_dict_values,
    normalize_dynamic_sections,
)
from meridian.lib.config.errors import (
    config_validation_error,
    validation_error_path,
    warn_config,
    warn_unknown_model_keys,
)
from meridian.lib.config.harness_models import PiHarnessProfileConfig
from meridian.lib.config.layers import iter_config_layers, read_config_payload
from meridian.lib.config.model_base import ConfigModel
from meridian.lib.config.models import (
    MeridianConfig,
)
from meridian.lib.config.project_paths import (
    ProjectConfigPaths,
)
from meridian.lib.config.project_root import (
    resolve_project_root_resolution,
    resolve_user_config_path,
)
from meridian.lib.config.schema import parse_env_scalar, parse_toml_scalar
from meridian.lib.config.user_only import USER_ONLY_SECTIONS, is_user_config_file, user_config_path
from meridian.lib.utils.json_shapes import is_json_object

_LEGACY_AGENTS_SECTION = "agents"
_FLATTENED_MODEL_SECTIONS = frozenset({"defaults", "spawn", "timeouts"})


class _ProjectAuthorityLike(Protocol):
    project_root: Path
    project_config_paths: ProjectConfigPaths


ConfigSourceName = Literal["builtin", "file", "user-config", "env var"]


class ConfigValueSource(BaseModel):
    """Provenance for one validated config field path."""

    model_config = ConfigDict(frozen=True)

    path: tuple[str, ...]
    source: ConfigSourceName
    env_var: str | None = None
    file: Path | None = None


class LoadedConfig(BaseModel):
    """Resolved config plus typed dynamic sections and field provenance."""

    model_config = ConfigDict(frozen=True)

    config: MeridianConfig
    dynamic: DynamicConfigSections
    sources: tuple[ConfigValueSource, ...] = ()


@dataclass(frozen=True)
class _NormalizedConfigLayer:
    values: dict[str, object]
    dynamic: dict[str, object]


OPTION_CATALOG = build_option_catalog(MeridianConfig)


def _assign_nested_value(
    target: dict[str, object],
    path: tuple[str, ...],
    value: object,
) -> None:
    current = target
    for part in path[:-1]:
        nested = current.get(part)
        if not isinstance(nested, dict):
            replacement: dict[str, object] = {}
            current[part] = replacement
            current = replacement
            continue
        current = cast("dict[str, object]", nested)
    current[path[-1]] = value


def _map_catalog_table(
    raw_value: dict[str, object],
    *,
    table_path: tuple[str, ...],
    target: dict[str, object],
    path: Path,
) -> None:

    for key, value in raw_value.items():
        option = OPTION_CATALOG.find_file_alias(table_path=table_path, key=key)
        if option is not None:
            _assign_nested_value(target, option.field_path, value)
            continue

        if isinstance(value, dict):
            _map_catalog_table(
                cast("dict[str, object]", value),
                table_path=(*table_path, key),
                target=target,
                path=path,
            )
            continue

        key_path = ".".join((*table_path, key))
        warn_config(f"Ignoring unknown Meridian config key '{key_path}' in '{path}'.")


def _nested_model_type(annotation: object) -> type[ConfigModel] | None:
    if isinstance(annotation, type) and issubclass(annotation, ConfigModel):
        return annotation
    return None


def _section_model(section: str) -> type[ConfigModel] | None:
    field = MeridianConfig.model_fields.get(section)
    if field is None:
        return None
    return _nested_model_type(field.annotation)


def _without_scalar_harness_keys(raw: dict[str, object], *, path: Path) -> dict[str, object]:
    """Skip ``[harness] <name> = "..."``, the removed per-harness model string.

    A harness's settings are a table, so a scalar is never a setting; erroring would stop
    every command until the file is hand-edited.
    """

    kept: dict[str, object] = {}
    for name, value in raw.items():
        if is_json_object(value):
            kept[name] = value
        else:
            warn_config(f"Ignoring unknown Meridian config key 'harness.{name}' in '{path}'.")
    return kept


def _legacy_agents_section_error(*, path: Path) -> ValueError:
    message = (
        f"Legacy section '[{_LEGACY_AGENTS_SECTION}]' is not supported in '{path}'. "
        "[agents] in meridian.toml is no longer supported. Agent overlays moved to mars.toml: "
        "define [agents.<name>] under mars.toml or mars.local.toml. See "
        f"{doc_ref('agents.md', "Change an agent's models")} for the new schema."
    )
    return ValueError(message)


def _normalize_toml_payload(
    *,
    payload: dict[str, object],
    path: Path,
) -> _NormalizedConfigLayer:
    try:
        return _normalize_toml_payload_values(
            payload=payload,
            path=path,
        )
    except ValueError as error:
        message = str(error)
        if str(path) in message:
            raise
        raise ValueError(f"{message.removesuffix('.')} in '{path}'.") from None


def check_config_text(text: str, *, path: Path) -> None:
    """Raise what loading ``path`` would raise if it held ``text``."""

    _normalize_toml_payload(payload=cast("dict[str, object]", tomllib.loads(text)), path=path)


def _normalize_toml_payload_values(
    *,
    payload: dict[str, object],
    path: Path,
) -> _NormalizedConfigLayer:
    normalized: dict[str, object] = {}
    dynamic: dict[str, object] = {}
    for key, raw_value in payload.items():
        if key == "project":
            # Identity is read by the precedence-exempt minimal loader.
            continue
        if key == _LEGACY_AGENTS_SECTION:
            raise _legacy_agents_section_error(path=path)
        if key == "git":
            # `[git."<url>"]` is read by plugin_api.config, from the user config only.
            if path != resolve_user_config_path(None):
                warn_config(f"Ignoring [git] in '{path}': it is read from your user config only.")
            continue
        if key in USER_ONLY_SECTIONS:
            if not is_user_config_file(path):
                warn_config(
                    f"Ignoring [{key}] in '{path}': it is read from '{user_config_path()}' only."
                )
            continue
        if key in DYNAMIC_SECTION_DESCRIPTORS:
            section = normalize_dynamic_sections(payload={key: raw_value}, path=path)
            normalized = merge_dynamic_sections(normalized, section)
            dynamic = merge_dynamic_sections(dynamic, section)
            continue

        section_model = _section_model(key)
        if section_model is not None:
            if key == "harness" and is_json_object(raw_value):
                raw_value = _without_scalar_harness_keys(raw_value, path=path)
            warn_unknown_model_keys(raw_value, model=section_model, source=key, file=path)
            normalized[key] = raw_value
            continue

        if key in _FLATTENED_MODEL_SECTIONS:
            if not is_json_object(raw_value):
                raise ValueError(f"Invalid value for '{key}' in '{path}': expected table.")
            _map_catalog_table(raw_value, table_path=(key,), target=normalized, path=path)
            continue

        option = OPTION_CATALOG.find_file_alias(table_path=(), key=key)
        if option is None:
            warn_config(f"Ignoring unknown Meridian config key '{key}' in '{path}'.")
            continue

        coerced = parse_toml_scalar(
            value_kind=option.value_kind,
            raw_value=raw_value,
            source=key,
        )
        _assign_nested_value(normalized, option.field_path, coerced)

    try:
        values = MeridianConfig.model_validate(normalized).model_dump(exclude_unset=True)
    except ValidationError as error:
        raise config_validation_error(
            error, path_formatter=_catalog_validation_error_path
        ) from None
    return _NormalizedConfigLayer(values=values, dynamic=dynamic)


def _env_alias_overrides() -> tuple[dict[str, object], tuple[ConfigValueSource, ...]]:
    values: dict[str, object] = {}
    sources: list[ConfigValueSource] = []
    for env_name, option in OPTION_CATALOG.env_options():
        raw_value = os.getenv(env_name)
        if raw_value is None:
            continue

        parsed = parse_env_scalar(
            value_kind=option.value_kind,
            raw_value=raw_value,
            env_name=env_name,
        )
        _assign_nested_value(values, option.field_path, parsed)
        sources.append(
            ConfigValueSource(
                path=option.field_path,
                source="env var",
                env_var=env_name,
            )
        )

    return values, tuple(sources)


def _catalog_validation_error_path(location: tuple[str | int, ...]) -> str:
    field_path = tuple(item for item in location if isinstance(item, str))
    option = OPTION_CATALOG.option_for_field_path(field_path)
    if (
        option is not None
        and len(field_path) == 1
        and option.canonical_key.partition(".")[0] in _FLATTENED_MODEL_SECTIONS
    ):
        return option.canonical_key

    return validation_error_path(location)


def _path_is_present(values: dict[str, object], path: tuple[str, ...]) -> bool:
    current: object = values
    for part in path:
        if not is_json_object(current) or part not in current:
            return False
        current = current[part]
    return True


def _iter_dynamic_source_paths(
    values: dict[str, object],
    prefix: tuple[str, ...] = (),
) -> tuple[tuple[str, ...], ...]:
    paths: list[tuple[str, ...]] = []
    for key, value in values.items():
        path = (*prefix, key)
        if path == ("hooks",):
            paths.append(path)
        elif is_json_object(value):
            paths.extend(_iter_dynamic_source_paths(value, path))
        else:
            paths.append(path)
    return tuple(paths)


def _record_layer_sources(
    sources: dict[tuple[str, ...], ConfigValueSource],
    layer: _NormalizedConfigLayer,
    *,
    source: Literal["file", "user-config"],
    file: Path,
) -> None:
    for option in OPTION_CATALOG.options:
        if _path_is_present(layer.values, option.field_path):
            sources[option.field_path] = ConfigValueSource(
                path=option.field_path,
                source=source,
                file=file,
            )
    for path in _iter_dynamic_source_paths(layer.dynamic):
        sources[path] = ConfigValueSource(path=path, source=source, file=file)


def load_config_with_sources(
    project_root: Path,
    *,
    authority: _ProjectAuthorityLike | None = None,
    user_config: Path | None = None,
) -> LoadedConfig:
    """Load validated config and provenance across all precedence layers.

    RuntimeOverrides fields (model, harness, effort, etc.) are NOT loaded
    from ENV here — they are read separately via RuntimeOverrides.from_env().
    """

    resolved_project_root = (
        authority.project_root.expanduser().resolve()
        if authority is not None
        else project_root.expanduser().resolve()
    )
    values: dict[str, object] = {}
    dynamic_values: dict[str, object] = {}
    sources: dict[tuple[str, ...], ConfigValueSource] = {}
    for layer in iter_config_layers(
        resolved_project_root,
        authority=authority,
        user_config=user_config,
    ):
        normalized = _normalize_toml_payload(
            payload=layer.payload,
            path=layer.path,
        )
        values = merge_nested_dict_values(
            values,
            normalized.values,
        )
        dynamic_values = merge_dynamic_sections(dynamic_values, normalized.dynamic)
        _record_layer_sources(
            sources,
            normalized,
            source="user-config" if layer.name == "user" else "file",
            file=layer.path,
        )
    env_values, env_sources = _env_alias_overrides()
    values = merge_nested_dict_values(values, env_values)
    for entry in env_sources:
        sources[entry.path] = entry

    try:
        config = MeridianConfig.model_validate(values)
        dynamic = DynamicConfigSections.model_validate(dynamic_values)
    except ValidationError as error:
        raise config_validation_error(
            error, path_formatter=_catalog_validation_error_path
        ) from None
    return LoadedConfig(
        config=config,
        dynamic=dynamic,
        sources=tuple(sources.values()),
    )


def load_config(
    project_root: Path,
    *,
    authority: _ProjectAuthorityLike | None = None,
    user_config: Path | None = None,
) -> MeridianConfig:

    return load_config_with_sources(
        project_root,
        authority=authority,
        user_config=user_config,
    ).config


def load_user_config(*, user_config: Path | None = None) -> MeridianConfig:

    values: dict[str, object] = {}
    resolved_user_config = resolve_user_config_path(user_config)
    if resolved_user_config is not None:
        normalized = _normalize_toml_payload(
            payload=read_config_payload(resolved_user_config),
            path=resolved_user_config,
        )
        values = normalized.values

    env_values, _ = _env_alias_overrides()
    values = merge_nested_dict_values(values, env_values)
    try:
        return MeridianConfig.model_validate(values)
    except ValidationError as error:
        raise config_validation_error(
            error, path_formatter=_catalog_validation_error_path
        ) from None


def _truthy_env_value(raw_value: str) -> bool:
    return raw_value.strip().lower() not in {"", "0", "false", "no", "off"}


def load_launch_config(project_root: str | Path | None = None) -> MeridianConfig:

    root = str(project_root or "").strip()
    if not root:
        return load_config(resolve_project_root_resolution().project_root)
    return load_config(Path(root).expanduser().resolve())


def resolve_pi_harness_profile(
    *,
    base_profile: PiHarnessProfileConfig | None = None,
    project_root: str | Path | None = None,
) -> PiHarnessProfileConfig:

    profile = (
        base_profile if base_profile is not None else load_launch_config(project_root).harness.pi
    )

    raw_load_all = os.getenv("MERIDIAN_PI_LOAD_ALL_EXTENSIONS")
    if raw_load_all is not None:
        return profile.model_copy(
            update={"load_all_pi_extensions": _truthy_env_value(raw_load_all)}
        )

    raw_disable = os.getenv("MERIDIAN_PI_DISABLE_MANAGED_BASH")
    if raw_disable is not None and _truthy_env_value(raw_disable):
        return profile.model_copy(update={"disable_managed_bash": True})

    raw_managed = os.getenv("MERIDIAN_PI_MANAGED_BASH")
    if raw_managed is not None and raw_managed.strip() == "0":
        return profile.model_copy(update={"disable_managed_bash": True})

    return profile


def load_config_for_launch(
    *,
    config_snapshot: dict[str, object] | None,
    project_root: Path,
) -> MeridianConfig:
    """The config a launch was prepared with: its snapshot, else the project's config now."""

    if config_snapshot:
        try:
            return MeridianConfig.model_validate(config_snapshot)
        except Exception:
            pass
    return load_config(project_root)

from __future__ import annotations

import tomllib
from dataclasses import dataclass
from typing import TYPE_CHECKING, Literal, cast

if TYPE_CHECKING:
    from pydantic import BaseModel

_OUTPUT_VERBOSITY_PRESETS = frozenset({"quiet", "normal", "verbose", "debug"})

# ``str_or_empty``: an empty string is a value of its own, not a mistake.
ValueKind = Literal["bool", "int", "float", "str", "str_or_empty", "str_list", "verbosity"]
DynamicMergeKind = Literal["nested_dict", "replace", "external"]


@dataclass(frozen=True)
class FileAlias:
    """One accepted TOML key spelling for a scalar config option."""

    table_path: tuple[str, ...]
    key: str


@dataclass(frozen=True)
class ConfigOptionMeta:
    """Metadata attached to one scalar MeridianConfig field."""

    canonical_key: str
    value_kind: ValueKind
    file_aliases: tuple[FileAlias, ...] = ()
    env_vars: tuple[str, ...] = ()
    command_visible: bool = True


@dataclass(frozen=True)
class ConfigOptionDescriptor:
    """Catalog entry for one metadata-backed scalar option."""

    canonical_key: str
    field_path: tuple[str, ...]
    value_kind: ValueKind
    file_aliases: tuple[FileAlias, ...]
    env_vars: tuple[str, ...]
    command_visible: bool

    @property
    def primary_env_var(self) -> str | None:
        return self.env_vars[0] if self.env_vars else None


@dataclass(frozen=True)
class DynamicSectionDescriptor:
    """Metadata for one non-scalar config section."""

    section_key: str
    merge_kind: DynamicMergeKind
    model: type[BaseModel] | None
    scaffold_lines: tuple[str, ...] = ()


def config_field(
    canonical_key: str,
    *,
    value_kind: ValueKind,
    file_aliases: tuple[FileAlias, ...] = (),
    env_vars: tuple[str, ...] = (),
    command_visible: bool = True,
) -> ConfigOptionMeta:
    """Attach Meridian-private config metadata to one Pydantic field."""

    return ConfigOptionMeta(
        canonical_key=canonical_key,
        value_kind=value_kind,
        file_aliases=file_aliases,
        env_vars=env_vars,
        command_visible=command_visible,
    )


def declared_env_var(model: type[BaseModel], field_name: str) -> str:
    """The env var a config field declares first (``config_field(env_vars=...)``)."""

    for item in model.model_fields[field_name].metadata:
        if isinstance(item, ConfigOptionMeta) and item.env_vars:
            return item.env_vars[0]
    raise ValueError(f"{model.__name__}.{field_name} declares no env var.")


def parse_toml_scalar(*, value_kind: ValueKind, raw_value: object, source: str) -> object:
    if value_kind == "bool":
        if not isinstance(raw_value, bool):
            raise ValueError(
                f"Invalid value for '{source}': expected bool, got "
                f"{type(raw_value).__name__} ({raw_value!r})."
            )
        return raw_value
    if value_kind == "int":
        if isinstance(raw_value, bool) or not isinstance(raw_value, int):
            raise ValueError(
                f"Invalid value for '{source}': expected int, got "
                f"{type(raw_value).__name__} ({raw_value!r})."
            )
        return raw_value

    if value_kind == "float":
        if isinstance(raw_value, bool) or not isinstance(raw_value, int | float):
            raise ValueError(
                f"Invalid value for '{source}': expected float, got "
                f"{type(raw_value).__name__} ({raw_value!r})."
            )
        return float(raw_value)

    if value_kind == "str_list":
        if not isinstance(raw_value, list):
            raise ValueError(
                f"Invalid value for '{source}': expected array[str], got "
                f"{type(raw_value).__name__} ({raw_value!r})."
            )
        parsed: list[str] = []
        for item in cast("list[object]", raw_value):
            if not isinstance(item, str):
                raise ValueError(
                    f"Invalid value for '{source}': expected array[str], got "
                    f"{type(item).__name__} ({item!r})."
                )
            normalized = item.strip()
            if not normalized:
                raise ValueError(f"Invalid value for '{source}': expected non-empty items.")
            parsed.append(normalized)
        return tuple(parsed)

    if not isinstance(raw_value, str):
        raise ValueError(
            f"Invalid value for '{source}': expected str, got "
            f"{type(raw_value).__name__} ({raw_value!r})."
        )

    normalized = raw_value.strip()
    if not normalized and value_kind != "str_or_empty":
        raise ValueError(f"Invalid value for '{source}': expected non-empty string.")

    if value_kind == "verbosity":
        lowered = normalized.lower()
        if lowered not in _OUTPUT_VERBOSITY_PRESETS:
            raise ValueError(
                f"Invalid value for '{source}': expected one of "
                f"{sorted(_OUTPUT_VERBOSITY_PRESETS)}, got {raw_value!r}."
            )
        return lowered

    return normalized


def parse_cli_scalar(*, canonical_key: str, value_kind: ValueKind, raw_value: str) -> object:
    normalized = raw_value.strip()
    if value_kind == "bool":
        if normalized.lower() not in {"true", "false"}:
            raise ValueError(f"Invalid value for {canonical_key}: expected true or false")
        return normalized.lower() == "true"

    if value_kind == "int":
        try:
            return int(normalized)
        except ValueError as error:
            raise ValueError(
                f"Invalid value for '{canonical_key}': expected int, got {raw_value!r}."
            ) from error

    if value_kind == "float":
        try:
            return float(normalized)
        except ValueError as error:
            raise ValueError(
                f"Invalid value for '{canonical_key}': expected float, got {raw_value!r}."
            ) from error

    if value_kind == "str_list":
        if not normalized:
            raise ValueError(
                f"Invalid value for '{canonical_key}': expected comma-separated values."
            )

        items: list[str]
        if normalized.startswith("["):
            try:
                parsed_obj = tomllib.loads(f"value = {normalized}")["value"]
            except tomllib.TOMLDecodeError as error:
                raise ValueError(
                    f"Invalid TOML array for '{canonical_key}': {raw_value!r}."
                ) from error
            if not isinstance(parsed_obj, list):
                raise ValueError(f"Invalid value for '{canonical_key}': expected array[str].")
            items = [str(item).strip() for item in cast("list[object]", parsed_obj)]
        else:
            items = [part.strip() for part in normalized.split(",")]

        filtered = [item for item in items if item]
        if items and not filtered:
            raise ValueError(f"Invalid value for '{canonical_key}': expected non-empty items.")
        return tuple(filtered)

    if not normalized and value_kind != "str_or_empty":
        raise ValueError(f"Invalid value for '{canonical_key}': expected non-empty string.")

    if value_kind == "verbosity":
        lowered = normalized.lower()
        if lowered not in _OUTPUT_VERBOSITY_PRESETS:
            raise ValueError(
                f"Invalid value for '{canonical_key}': expected one of "
                f"{sorted(_OUTPUT_VERBOSITY_PRESETS)}, got {raw_value!r}."
            )
        return lowered

    return normalized


def parse_env_scalar(*, value_kind: ValueKind, raw_value: str, env_name: str) -> object:
    if value_kind == "bool":
        normalized = raw_value.strip().lower()
        if normalized in {"0", "1"}:
            return normalized == "1"
        return parse_cli_scalar(canonical_key=env_name, value_kind=value_kind, raw_value=raw_value)
    if value_kind == "int":
        try:
            return int(raw_value.strip())
        except ValueError as error:
            raise ValueError(
                f"Invalid environment override '{env_name}': expected int, got {raw_value!r}."
            ) from error

    if value_kind == "float":
        try:
            return float(raw_value.strip())
        except ValueError as error:
            raise ValueError(
                f"Invalid environment override '{env_name}': expected float, got {raw_value!r}."
            ) from error

    normalized = raw_value.strip()
    if not normalized and value_kind != "str_or_empty":
        raise ValueError(f"Invalid environment override '{env_name}': expected non-empty string.")
    return normalized


def normalize_runtime_scalar(value: object) -> object:
    if isinstance(value, tuple):
        return tuple(str(item) for item in cast("tuple[object, ...]", value))
    return value

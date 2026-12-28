"""The idle settings in effect for one harness: environment, then its table, then `[idle]`."""

from __future__ import annotations

import os
from collections.abc import Mapping
from typing import Annotated

from pydantic import BaseModel, ConfigDict, TypeAdapter, ValidationError

from meridian.lib.config.harness_models import HarnessIdleConfig, WakePolicy
from meridian.lib.config.loader import OPTION_CATALOG
from meridian.lib.config.models import IdleConfig, MeridianConfig
from meridian.lib.config.schema import ConfigOptionDescriptor, parse_env_scalar


class IdlePolicyConfig(BaseModel):
    """Fully resolved idle policy for one harness operation."""

    model_config = ConfigDict(frozen=True, strict=True)

    enabled: bool
    push_seconds: int
    long_turn_seconds: int
    quick_turn_push_seconds: int
    warn_minutes: int
    warn_email: bool
    late_fire_tolerance_seconds: int
    ttl_seconds: int | None
    wake: WakePolicy
    keepwarm: bool
    keepwarm_pings: int
    state_reminder: bool
    compact_min_tokens: int
    min_warm_tokens: int

    def is_small(self, context_tokens: int | None) -> bool:
        """Whether a context is too small to be worth a warm cache; an unknown size is not."""

        return context_tokens is not None and context_tokens < self.min_warm_tokens


def _idle_policy_options() -> dict[str, ConfigOptionDescriptor]:
    options: dict[str, ConfigOptionDescriptor] = {}
    for option in OPTION_CATALOG.options:
        path = option.field_path
        if path[:1] == ("idle",):
            options[path[-1]] = option
        elif len(path) == 4 and path[0] == "harness" and path[2] == "idle":
            options.setdefault(path[-1], option)
    return options


_IDLE_POLICY_OPTIONS = _idle_policy_options()


def _env_value(
    env: Mapping[str, str],
    option: ConfigOptionDescriptor | None,
) -> object | None:
    if option is None or option.primary_env_var is None:
        return None
    raw = env.get(option.primary_env_var)
    if raw is None:
        return None
    value = parse_env_scalar(
        value_kind=option.value_kind,
        raw_value=raw,
        env_name=option.primary_env_var,
    )
    # An env value meets the constraints a file value does: those of the option's own field
    # (the empty string only keeps ``Annotated`` valid for a field with none).
    owner = IdleConfig if option.field_path[0] == "idle" else HarnessIdleConfig
    field = owner.model_fields[option.field_path[-1]]
    try:
        checked: object = TypeAdapter[object](
            Annotated[(field.annotation, *field.metadata, "")]
        ).validate_python(value)
        return checked
    except ValidationError as error:
        raise ValueError(
            f"Invalid environment override '{option.primary_env_var}': {error.errors()[0]['msg']}."
        ) from error


def effective(
    field: str,
    harness: str,
    config: MeridianConfig,
    env: Mapping[str, str] | None = None,
) -> object:

    policy_option = _IDLE_POLICY_OPTIONS.get(field)
    if policy_option is None:
        raise ValueError(f"Unknown idle config field: {field!r}")
    values = os.environ if env is None else env
    normalized_harness = harness.strip().lower()
    profile = config.harness_profile(normalized_harness)
    specific_option = OPTION_CATALOG.option_for_field_path(
        ("harness", normalized_harness, "idle", field)
    )
    global_option = OPTION_CATALOG.option_for_field_path(("idle", field))

    value = _env_value(values, specific_option)
    if value is not None:
        return value
    value = _env_value(values, global_option)
    if value is not None:
        return value

    if (
        specific_option is not None
        and profile is not None
        and field in profile.idle.model_fields_set
    ):
        return getattr(profile.idle, field)
    if global_option is not None and field in config.idle.model_fields_set:
        return getattr(config.idle, field)
    if specific_option is not None and profile is not None:
        return getattr(profile.idle, field)
    if global_option is not None:
        return getattr(config.idle, field)
    # A harness with no idle profile has no setting of its own: the field's default applies.
    return HarnessIdleConfig.model_fields[field].default


def resolve_policy(
    harness: str,
    config: MeridianConfig,
    env: Mapping[str, str] | None = None,
) -> IdlePolicyConfig:

    values = {field: effective(field, harness, config, env) for field in _IDLE_POLICY_OPTIONS}
    policy = IdlePolicyConfig.model_validate(values)
    if policy.keepwarm_pings > 0:
        return policy
    # Zero or fewer pings means keepwarm off. The reply keeps a usable count so that a
    # session's `/keepwarm on`, and any mod that reads the count alone, still behave.
    return policy.model_copy(
        update={
            "keepwarm": False,
            "keepwarm_pings": IdleConfig.model_fields["keepwarm_pings"].default,
        }
    )

# Configuration

Hook configuration provenance follows the highest layer defining the section,
while the hooks owner aggregates rows across layers, including when a higher
section is empty. Workspace configuration is owned and merged separately.

Claude resolves its spawn-watch option from the control root; native agent
routing follows Mars-installed agents rather than project config.

KB `mars/model-resolution.md` ("Policies and fallback") explains how routing
and per-launch policy layer over project config.

`HarnessProfileConfig.model` is retained only for 0.31 compatibility. It has no launch
reader. Explicit file values, string shorthand and registered env aliases warn through
`config_deprecated_keys` and `warn_config` at file/env load; defaults and internal
snapshot validation do not. Do not add it to model selection.

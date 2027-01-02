# Bundled Meridian skills

Keep actionable command syntax aligned with help, and retain judgment that help
cannot provide. Name skills with the `__meridian` suffix for Mars collision
handling. Avoid dependencies on package-specific agent or skill names.

Use `metadata.mode: primary` for lead-only triggers, shown to a root launch and to
primary-mode spawns: Mars warns on unknown top-level keys and Meridian does not read
top-level `mode`.

These are for the Python program alone. The Rust one has its own in `crates/meridian/skills/`: a
change that holds for both goes into both.

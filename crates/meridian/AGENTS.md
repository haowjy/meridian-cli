# meridian-next

This proof runs beside Python Meridian, never against its state or sockets.
Read [.context/CONTEXT.md](.context/CONTEXT.md) and
[.context/state-machines.md](.context/state-machines.md) before changing launch,
the wire format, or recovery. Keep native harness logic in `meridian-harness`;
the holder's log and writer handoff are a versioned process boundary.

For the crash proof, first build the sibling binary with
`cargo build --locked -p meridian-hold`, then run
`cargo test --locked -p meridian --features crash-points --test restart`.
The default build must never honor crash or fake-harness inputs.

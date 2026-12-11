# meridian-next

This proof runs beside Python Meridian, never against its state or sockets.
Read [.context/CONTEXT.md](.context/CONTEXT.md) and
[.context/state-machines.md](.context/state-machines.md) before changing launch,
the wire format, or recovery. Keep native harness logic in `meridian-harness`;
the holder's log and writer handoff are a versioned process boundary.

For the crash proof use the [black-box kill matrix](.context/CONTEXT.md#run-the-kill-matrix).
The default build must never honor crash or fake-harness inputs.

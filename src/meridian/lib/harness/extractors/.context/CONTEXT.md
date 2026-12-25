# Attempt-fact contracts

OpenCode V2 prefers the event-named native reply over streamed text. An unavailable exact lookup falls back to the stream, not another message or an ambient database.

OpenCode can report a native permission denial only when an attempted call appears in its stream. Removing a tool from the model's catalog produces no attempted-call event, so no denial can be journaled.

`AttemptFacts.usage_limit` says an account limit failed the attempt. Each fold reads it from the CLI's own error type, falling back to error text only where the CLI has no field, and a later good turn clears it. Unknown parts stay absent. A provider that is overloaded or at capacity is not an account limit. Finalization writes it to `usage-limit.json` for the reader; nothing may use it to delay or refuse a launch, because the user can reset a quota or switch accounts at any moment.

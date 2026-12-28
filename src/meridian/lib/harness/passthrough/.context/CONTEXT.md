# Managed-primary attach contracts

Codex's port reservation closes the socket before the backend binds, leaving a race. The caller handles `PortBindError` by choosing a new port.

Codex `resume --remote` rejects permission overrides such as `--add-dir`; workspace roots go to the app-server configuration.

OpenCode's connection posts a starting prompt to the session before the TUI attaches, on V1 and V2. The TUI then loads the session: the prompt, the answer so far, and any open permission request or question. Never pass V2's TUI `--prompt`: it submits as soon as it knows any agent, before the agents from config load, so the prompt and later typed turns run as OpenCode's Build agent without Meridian's prompt or permission rules (seen on 2.6.7). V1's `attach` has no such flag.

OpenCode V2's server password travels in `ObserverEndpoint.client_env` to the TUI process, not to spawn artifacts. The client does not accept URL userinfo or a password flag.

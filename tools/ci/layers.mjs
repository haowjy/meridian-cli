/**
 * What `check-layers.mjs` holds the Rust crates to. In a view, a module may import its own layer and
 * the ones below it.
 */

/** Crates that must never be among a crate's dependencies, of any kind and on any system. */
export const FORBIDDEN_DEPENDENCIES = {
  // Meridian Flow's runner will use the engine too, without any of these.
  "crates/meridian-engine": ["meridian", "meridian-sync", "rusqlite", "tokio"],
};

/** Files that decide and do no I/O, and what they may therefore not name. */
export const PURE_FILES = [
  "crates/meridian-engine/src/claude.rs",
  "crates/meridian-engine/src/codex.rs",
  "crates/meridian-engine/src/core.rs",
  "crates/meridian-engine/src/events.rs",
  "crates/meridian/src/daemon/state.rs",
];
export const IMPURE_PATHS = [
  "libc",
  "rusqlite",
  "std::env",
  "std::fs",
  "std::net",
  "std::os",
  "std::process",
  "std::thread",
  "tokio",
  "windows_sys",
];

/** Only these may name a CLI's module, so that a new CLI is one adapter and its registration. */
export const HARNESSES = {
  crate: "crates/meridian-engine",
  modules: ["claude", "codex"],
  registeredIn: ["adapter.rs", "lib.rs"],
};

/** `platform::rename` waits for a virus scanner that holds the file; the standard one fails. */
export const PLATFORM = {
  crate: "crates/meridian",
  directory: "platform/",
  onlyThere: "fs::rename",
  instead: "platform::rename",
};

/** Highest first. `lib` and `main` stand for what `lib.rs` and `main.rs` hold themselves. */
export const LAYERS = {
  "crates/meridian-engine": [
    { name: "conversation", modules: ["core"] },
    { name: "CLIs", modules: ["claude", "codex"] },
    { name: "adapter contract", modules: ["adapter"] },
    { name: "events", modules: ["events"] },
    { name: "starting and cleaning up", modules: ["lib"] },
    { name: "system", modules: ["platform", "resolve"] },
    { name: "records", modules: ["record", "windows_process"] },
  ],
  "crates/meridian": [
    { name: "command line", modules: ["main"] },
    { name: "terminal", modules: ["attach"] },
    { name: "asking the daemon", modules: ["client"] },
    { name: "long-lived programs", modules: ["daemon", "worker"] },
    { name: "what is said", modules: ["wire"] },
    { name: "callers and the running file", modules: ["image", "limits"] },
    { name: "connections and the home", modules: ["transport"] },
    { name: "worker lock and detaching", modules: ["lib"] },
    { name: "system", modules: ["platform"] },
  ],
};

/** Imports of a higher layer that are there today, by crate, edge and file. Only ever remove one. */
export const ALLOWED_UPWARD_IMPORTS = {
  "crates/meridian-engine": {
    // `HarnessKind` picks its CLI's adapter in the file that holds the adapters' contract.
    "adapter -> claude": ["crates/meridian-engine/src/adapter.rs"],
    "adapter -> codex": ["crates/meridian-engine/src/adapter.rs"],
    // `EngineError`, `AttemptSpec` and `LaunchMode` are declared in lib.rs.
    "platform -> lib": [
      "crates/meridian-engine/src/platform/mod.rs",
      "crates/meridian-engine/src/platform/unix.rs",
      "crates/meridian-engine/src/platform/windows.rs",
    ],
    "record -> lib": ["crates/meridian-engine/src/record.rs"],
    "resolve -> lib": ["crates/meridian-engine/src/resolve.rs"],
  },
  "crates/meridian": {
    // `describe` is in main.rs.
    "attach -> main": ["crates/meridian/src/attach.rs"],
    // The registry value that marks a boot is a `transport::random_id`.
    "platform -> transport": ["crates/meridian/src/platform/windows.rs"],
  },
};

/** Modules that are in an import cycle today, all by the imports above. Only ever remove one. */
export const ALLOWED_CYCLE_MEMBERS = {
  "crates/meridian-engine": [
    "adapter",
    "claude",
    "codex",
    "lib",
    "platform",
    "record",
    "resolve",
  ],
  "crates/meridian": ["attach", "lib", "main", "platform", "transport"],
};

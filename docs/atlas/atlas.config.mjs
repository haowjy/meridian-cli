/*
 * The system atlas: Meridian, Mars, meridian-comms and how they meet.
 * Check it:  tools/atlas check docs/atlas/atlas.config.mjs
 * View it:   tools/atlas serve docs/atlas/atlas.config.mjs   (http://localhost:4848/atlas/)
 * The engine's README (skills/atlas/assets/atlas in meridian-base) explains every key. The engine's import checks read JS and TS only,
 * so for this Python tree the code checks are Paths, coverage and the state machine index.
 */
export default {
  title: "Meridian system atlas",
  root: "../..",
  repo: "haowjy/meridian-cli",
  branch: "main",
  pagesDir: "docs/atlas",
  // Each package directory, and the Rust crate, lies under some box's Paths.
  coverage: [
    { glob: "src/meridian/*" },
    { glob: "src/meridian/lib/*", needs: "__init__.py" },
    { glob: "crates/*" },
  ],
  stateMachines: {
    index: ".context/state-machines/index.md",
    pages: ":(glob)**/*state-machines*.md",
  },
  documents: [
    { title: "Design constraints", path: ".context/design-constraints.md" },
    { title: "Commands", path: "docs/reference/commands.md" },
    { title: "Configuration", path: "docs/reference/configuration.md" },
  ],
  nav: { machines: "State machines" },
};

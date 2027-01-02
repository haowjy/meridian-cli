# Check Markdown, guides and Mermaid diagrams

Run `meridian check <path> --strict` after writing, moving, renaming or linking Markdown pages,
`AGENTS.md` or `.context/CONTEXT.md` guides, or Mermaid diagrams, before committing. Fix what it reports and
rerun until it prints `No issues found`. `meridian check -h` lists the syntax and what each check catches.

## What it leaves to you

- **Heading anchors and URLs.** `#section` fragments and external links (`https://...`, `mailto:`) are never
  checked on disk or over the network.
- **Mermaid grammar and layout.** The check verifies only the diagram type, closed `%%{...}%%` directives, and
  matched `end` lines for block openers (`subgraph`, `loop`, `alt`, `if`, `opt`, `par`, `rect`). A clean run does
  not guarantee a diagram renders; read complex diagrams yourself.
- **Orphan pages.** Only outgoing links are checked. After moving, merging or deleting a page, search for
  inbound links that should point to the new place.
- **Fenced code blocks.** Links, conflict markers and `> [!FLAG]` lines inside fenced code are skipped.

## Common mistakes

- **Passing a context name instead of a path.** `meridian check` takes filesystem paths only: passing `kb` or
  `work` looks for a folder of that name in the current directory. Pass the path variable from your briefing, such
  as `"$MERIDIAN_CONTEXT_KB_DIR"`.
- **Running without `--strict`.** Broken links outside `AGENTS.md` and `.context/CONTEXT.md`, `[[wikilinks]]`,
  open `> [!FLAG]` blocks and a `.context/CONTEXT.md` without an `AGENTS.md` are warnings and exit `0`. Pass
  `--strict` before committing.
- **Trusting a 0-file pass.** Build and tool directories (`.git`, `node_modules`, `build`, `dist`, virtualenvs,
  caches) and symlinks to directories are skipped without notice, and scanning 0 files exits `0`. Read the counts
  on the summary line; to check inside a skipped or symlinked folder, pass that folder or file directly.
- **Misusing `.kgignore`.** `.kgignore` is read only from the root of a directory you pass (not parent folders and
  not for a single file) and excludes files from `links` only: Mermaid diagrams and guides in those files are
  still checked. Directories such as `archive/` are checked until `.kgignore` lists them. Exclude generated,
  vendored or archived material; never ignore a broken page to make the check pass.

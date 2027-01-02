# Work Items

Small direct tasks can run without a work item. Start one when an effort needs shared notes or
tracking across sessions:

```bash
meridian work start "NAME"
```

Attach to an existing item with `meridian work switch NAME`; delegated spawns inherit the
attachment. Point an item at the directory where its work happens with `meridian work task-dir PATH`,
and keep its phase visible with `meridian work update --status PHASE`. `meridian work -h` lists the
commands and options.

## Grouping, Renames, and Links

- **Items inside items:** attach a sub-effort to a parent with `--parent` on `meridian work start`
  or `meridian work update` (`--no-parent` clears it). `meridian work list` indents children under
  their parent and `meridian work show` lists them. Finishing or renaming one leaves the other alone.
- **Renames:** `meridian work rename` updates the item's name without moving its folder, so running
  sessions keep writing through their work link and every old name still finds the item.
- **Links:** symlinked work item folders count as items; two links to the same folder are one item.

## Notes, Scratch, and Finishing

Keep notes, briefs, and reports in the work directory (`meridian work path`). Put throwaway files
(probes, clones, logs, builds) in the folder `meridian scratch` prints, which the system clears.

Handing work off for review is not finishing it: set a status such as `in-review` and leave the
item open until the work is accepted and cleaned up. Then run `meridian work done NAME`, which
marks it done without moving its folder (`meridian work start NAME` or
`meridian work update NAME --status open` opens it again). Finish an item only when you own its
lifecycle; a session stays attached until `meridian work switch` or `meridian work start` enters
another.

# Dashboard

`meridian dashboard` is replaced by the Rust rewrite, so keep it thin: a route validates its
input, calls one `lib/ops/` function and sends that model. State rules (a work item's attention, display state, sort order, what a file read refuses)
belong in `lib/ops/work_views.py` and `lib/ops/graph_view.py`, never in `static/*.js`. A
live primary's state and its words come from `primary_status` in `lib/ops/spawn/display.py`, the function
`meridian live` prints from, so the page and the CLI can't disagree.

It serves untrusted text (transcripts, reports, work files) to a browser. Keep:

- `127.0.0.1` only, `GET`/`HEAD` only, the trusted-host list, no CORS headers, no auth and no
  remote access of its own. Port forwarding is how it is reached from elsewhere, so every URL
  the page uses stays relative.
- Markdown rendered in Python (`render_markdown`, raw HTML off, images as links). A model field
  the page shows as Markdown is typed `MarkdownText`; the page sets `innerHTML` only from those.
- The CSP: no inline script or style, no remote fetch. Nothing on the page types into a
  terminal or changes state; commands are copy buttons.
- Every response, errors included, passes `_guard`, which adds the security headers and the
  restart notice's version header: a failing read is when the notice matters most, so an error
  is a JSON response from a handler or `_guard`, never Starlette's bare 500.
- Read objects built per request (plain `def` routes run on worker threads); the `live`
  listing and `live_primaries` are shared for three seconds (`_Shared`), and `/api/graph`
  responses are cached for four seconds (`_graph_cache`).
- Static frontend uses native ES modules (`static/{app,dom,list,session,graph}.js`) with zero
  build step; graph overlays (tooltip, `+N` menu, floating preview card) are plain HTML
  positioned via CSSOM `translate` (CSP-safe) over the SVG canvas.

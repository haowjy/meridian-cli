//! What an adapter tells over lost connections, in orders that nobody thought of: a small server with a state of its
//! own, and a generator that picks what happens next. `PROPTEST_CASES=200000` searches longer than the 256 by default.

mod codex;
mod host;
mod opencode;

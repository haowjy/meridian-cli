# Searching conversations

`session search` has two ways. **In one named session** it reads the conversation and finds any piece of text. **Across sessions** it finds words, in
an index. `session_search.rs` has both and the answer; `words.rs` the rule of what a hit is, `index.rs` the file, and `fill.rs` the program that
fills it.

- **`state/search-v1.sqlite3` is never the only copy of anything.** One file for the whole machine, as the scope of a search is a choice of
  conversations and not of files. It may be deleted at any time; a damaged one is, by the next filling.
- **Raise `index::VERSION` when the same conversation would give another text, another item number or other words**: after a change in a CLI's reader
  (`transcript.rs` in the engine), `units.rs` or `words::for_index`. What is in the index already isn't read again, as its files haven't
  changed, and a hit would open the wrong item. The number is in the file's name, so an older build goes on with its own file, and the newest to fill deletes the others.
  An older one then makes its own again, which takes minutes: two builds that are used in turn do that each time.
- **A row of the index is a block of some 64 KB of a conversation, not an item.** With a row for each of 700,000 items, a common word took seconds.
  Now the index says which blocks may have it, and `Query::find` looks in each item of those, newest conversation first, until there are enough.
  So `words::for_index` has to give the index every word that `Query::find` can find; where the index finds more, that costs time and is no wrong hit.
- **A block is written again only when its text has changed** (`hash`), and what comes after the last one is deleted. That is why a conversation of
  100 MB that goes on costs its reading and not its indexing, and why an earlier item that changed is found as it is now.
- **The daemon only says which conversations there are** (`thread.conversations`). The program that searches reads the index itself, and checks the files
  of those threads alone that did something since they were read, or are alive. It waits 150 ms for what is behind and counts the rest as pending.
- **One program fills at a time** (`run/search.lock`), for all who search, and goes on when they have ended. It looks at the files of all conversations,
  so it also finds what was said without Meridian. It is brisk for 300 ms, for who waits for what was said just now, and then of low priority.
- **No error and no log has a word of a search or a conversation**: `index::failed` passes on SQLite's code and not its text, which can quote the query.
- **An OpenCode session's `time_updated` doesn't change with its messages.** Its stamp is the number of its last event (`opencode/transcript.rs`).

On one person's history of 8,165 conversations with 2.8 GB of text, the file has 1.8 GB and is filled in 2 to 4 minutes with 56 MB of memory. Three ways
that were tried and given up: an index of word beginnings (`prefix = '3'`) makes the file a third larger and the filling twice as long, for 180 ms on the commonest
words; one file for each project makes `--global` open hundreds; a row for each item is above.

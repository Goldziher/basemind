# Git history

The git tools read history, blame and diffs without shelling out to `git`. History queries go
through a git-history index built after a scan (a first build runs in the background, see
`basemind manual indexing`), so commits touching a path come back in tens of microseconds; before
it is ready they walk git directly. They need the workspace to be a git
repository.

| Question | MCP call | CLI |
|---|---|---|
| What changed recently? | `git_log {}` | `basemind git log` |
| Which commits touched a file? | `git_log {"path":"src/store.rs"}` | `basemind git log --path src/store.rs` |
| Which commit mentions X? | `git_log {"query":"fix race"}` | `basemind git log --query "fix race"` |
| What did this author commit? | `git_log {"author":"ada"}` | `basemind git log --author ada` |
| When did a symbol change? | `git_log {"path":"src/store.rs","symbol":"open"}` | `basemind git log --path src/store.rs --symbol open` |
| Show one commit in full | `git_log {"rev":"HEAD~1"}` | `basemind git log --rev HEAD~1` |
| Who wrote these lines? | `git_blame {"path":"src/store.rs","line":120,"end_line":160}` | `basemind git blame src/store.rs --line 120 --end-line 160` |
| Who wrote this symbol? | `git_blame {"path":"src/store.rs","symbol":"open"}` | `basemind git blame src/store.rs --symbol open` |
| What is dirty in the working tree? | `git_diff {}` | `basemind git diff` |
| What did I change in a file? | `git_diff {"path":"src/store.rs"}` | `basemind git diff src/store.rs` |
| Diff a file between revisions | `git_diff {"path":"src/store.rs","from":"HEAD~1","to":"HEAD"}` | `basemind git diff src/store.rs --from HEAD~1 --to HEAD` |
| Which symbols were added or removed? | `git_diff {"path":"src/store.rs","from":"HEAD~5","structural":true}` | `basemind git diff src/store.rs --from HEAD~5 --structural` |

## Contracts

- `git_log` with no arguments is a recency window; `query` (commit message) and `author` (name and
  email) find a commit arbitrarily far back and combine with each other. `symbol` needs `path`, or a
  `symbol_id` passed as `symbol` instead, which pins its file and line. A symbol history carries the
  pinned definition's `symbol_id`, `qualified_name` and `span` (absent when the working tree
  no longer defines it). `encoding` (`utf8` default, `utf16`) sets the unit of its span columns.
- A symbol's history and a directory's history (a `path` ending in `/`) read one window of commits
  per page: an empty page with `truncated_reason: "span_limit"` and a `next_cursor` is not the end.
  Follow the cursor until it is absent. A directory page also reports `commits_reached`, how many
  commits (newest first) it and the pages before it have gone through, and `total_commits`, the
  commits in the history, when the git-history index serves it, so a caller can judge how far a
  rarely touched directory has left to go.
- `git_blame` locates a `symbol` in the file as it is at `rev` (default HEAD), so a symbol that
  exists only uncommitted is not found. `line` / `end_line` are 1-based and inclusive.
- A file's history, and a symbol's, comes from the git-history index when it holds HEAD, and a path
  no commit touches answers at once. Without it each page tests at most 10 000 commits of the live
  history: a page cut there says `truncated_reason: "span_limit"`, and its `next_cursor` goes on
  further back.
- `git_diff` with `path` diffs against HEAD by default (`from`) and the working tree (`to`). A diff
  stops at 200 hunks or 128 KiB and sets `truncated`; it has no cursor, so narrow `from` / `to`. A
  structural diff compares `from` with the indexed working tree and takes no `to`. Both kinds
  compare the working tree in the form git stores, as `git diff` does: line endings per `core.autocrlf` and
  `.gitattributes`, clean filters such as Git LFS run. A filter that fails is an error.
- A shallow clone sets `truncated` with `truncated_reason: "shallow_clone"`: an absent commit is
  then inconclusive. Answers taken while the clone is shallow are not cached, so the call after a
  `git fetch --unshallow` answers from the full history.
- A repository with no commits yet answers as a new project, not a fault: `git_log` with no
  filter returns an empty `commits` list with `note: "this repository has no commits yet"`, and
  every operation that needs a HEAD (blame, a path's or a symbol's history, a revision, a search)
  refuses with `unavailable` and names the way out: commit, and for a one-shot CLI run
  `basemind scan`. `git_diff` with no arguments still reports the working-tree status.

## Bare repositories

A bare clone (`git clone --bare`, `--mirror`) or a bare repository handed to the library works for
history, blame, tree listing and revision diffs: they need only the object database. The workspace
root guard accepts a bare repository root. The operations that need a work tree (`git_diff` with no
`to`, the dirty-file status, `changed` scopes built on it) fail with an `unavailable` error, never a
result carrying a `notice`: the message reads "<operation> is unavailable for a bare repository: it
has no work tree". They never read outside the repository directory. Library users open one with
`Repo::open_bare(path)`, or wrap a `gix::ThreadSafeRepository` they opened with `Repo::from_gix`.
Scanning a bare repository's tree at a revision is a separate step.

## How a symbol's history compares bodies

`git_log` with `symbol` lists the commits where the symbol's body changed. The comparison is chosen
by `hash_mode`, `basemind git log --symbol <name> --hash-mode <mode>` or
`basemind git symbol-history <path> <name> --hash-mode <mode>`. The `git_log` tool accepts the same
`hash_mode` argument but does not advertise it in its schema.

| Mode | A commit counts as a change when |
| --- | --- |
| `normalized` (default) | the bytes differ after comments are removed and whitespace runs collapsed |
| `structural` | the syntax tree differs: a name, an operator, a keyword or a literal's contents |
| `structural-loose` (CLI) or `structural_loose` (`git_log` `hash_mode`) | as `structural`, except a literal's contents, so a number or string edit is not a change |

Comments, whitespace, brackets, commas, semicolons and line ends never count in the structural modes.

Symbol history follows the file across a rename: when the commits touching `path` run out at a commit
that renamed an older file into it, the walk continues with that file's earlier commits, and the
cursor carries the file so the pages stay in one list. A definition moved to a *different* file is
followed only with `follow_moves` (`git_log` has no such field; CLI `--follow-moves`): the definition
that appears is paired with one that disappeared in the same
commit with an equal body fingerprint. Off by default; the history then ends at the move and `notes`
names the file the definition came from.

## CLI shorthands and CLI-only commands

`basemind git status`, `basemind git recent`, `basemind git touching <path>`,
`basemind git search <query>`, `basemind git show <rev>`, `basemind git symbol-history <path> <name>`,
`basemind git blame-symbol <path> <name>` and `basemind git diff-outline <path>` each stand for one
shape of the calls above. `basemind git churn` ranks the most frequently changed files and
`basemind git by-path <regex>` finds commits whose changed paths match a regex.
Each churn row also carries `lines_changed`, the lines the window's commits added plus the lines they
removed, counted against a commit's first parent (a binary file, a file over 4 MiB, a submodule and a
repository's first commit count zero), and `ownership`: the `top_author`, their `top_share` and the
`bus_factor`, weighted by changed lines (a commit that changed none counts once). `--sort lines`
ranks by `lines_changed` instead of commits, then commits, then path. `--mailmap <path>` reads a
git mailmap and folds the emails one person committed under onto the email that person is known by,
so that person's lines count once in `ownership`. A file a commit in the window
moved is one row at its newest path, its earlier commits counted under it, with the oldest path it had
in `old_path`; the move's source is not a deleted file. The counts are stored in the git-history
index, which a binary of this version rebuilds once; while it does not answer for HEAD the live walk
computes them for the window, slower, with the same counts, and the answer says so with `partial`.
`basemind git hotspots` lists the files where change and size meet: the commits and authors in a
window (`--since`, default `90d`), lines, symbols, the longest function and importers, keeping the
files with two or more of these in the top 10% of the files changed in the window. It prints raw
numbers, no score; `--path` narrows it and `--limit` caps the rows (default 20). Each file row also
carries `lines_changed`, the lines the window's commits added and removed, counted as `git churn`
counts them (a file moved inside the window counts its earlier commits under its newest path).
Rows rank by how many signals they share, then by commits; `--sort lines` ranks by `lines_changed`
instead, then commits. `--mailmap <path>` folds the emails one person committed under onto the
email that person is known by in `ownership` and `authors` (file rows only; refused with
`--granularity symbol`). When no git-history index answers for
HEAD the window is walked live and the answer sets `partial`. The window ends at
HEAD's commit time, or at the end of the UTC day `--until YYYY-MM-DD` names, or at the commit time of
`--rev <revision>` (not both); lines, symbols, the longest function and importers are then still read
from the current index, which the answer says in `notes`. It counts the commits authored in the window; a rebased or merged branch whose commits
keep older author dates is passed over, not taken for the window's start. Each row also carries
`ownership`: the `top_author` (lowercased email), their `top_share` of the file's commits in the window
as a whole percentage, and the `bus_factor`, the fewest authors whose commits together make up 80% of
them (1 for a file with one author, 3 for an even three-way split). Shares count commits, not changed
lines.
With `--granularity symbol` it ranks the function-like symbols of those files instead: the commits in
the window that changed the symbol's body (its introduction counts) and their authors, lines,
parameters, the deepest nesting and the cyclomatic count, keeping the symbols with two or more factors
in the top 10% of the symbols considered. A symbol's churn compares the normalized body fingerprint
`git log --symbol` uses, over at most the 50 newest commits of the window that touch its file, each
commit against its own first parent; when a file changed more often, `truncated_reason` is
`symbol_history_cap` and a note names how many files were cut. Each symbol row carries the raw
factors and their `percentiles`: the share of the other symbols with a lower value, so a tied
maximum reads below 100 and a value every symbol shares is 0.
Renames are not followed, so a file moved inside the window counts its earlier commits under the path
it had then. There is no composite score in either mode.
`basemind git cochange <path>` lists the files that changed in the same commits as one file, over
the same window (`--since`, default `90d`): `support` is the commits touching both, `confidence`
that over the commits touching `<path>`, `lift` how far above chance the two change together, and
`last_seen` the newest shared commit. Commits touching more than `--max-files` files (default 50)
are skipped, files with the `generated` or `vendored` role are left out unless named with
`--include-role`, and `--min-support` (default 2) and `--limit` (default 20) bound the rows. The
answer reports `commits_considered` and the window. It measures change together, not dependency:
two files can change together with no import between them. A file moved inside the window is
followed: its commits under the old path count under the newest one, and `<path>` may name either.
That needs the git-history index to answer for HEAD; when the live walk answers, a note says renames
are not followed.
`basemind git symbol-diff <base> [--to <rev>]` lists the symbols that differ between two revisions
(`--to` defaults to `HEAD`; `--path` narrows it; `--max-tokens` bounds the list and sets `truncated`).
Each change is `added`, `removed`, `renamed` (the same text under a new name, with `old_name`),
`signature_changed`, `body_changed` or `format_only` (comments and whitespace only), with the symbol's
line span on each side. A file git pairs with a rename pairs its symbols across it and the change
names the `old_path`. The symbols are read from the blobs at the two revisions, so a dirty working
tree or another checked-out branch does not change the answer. Symbols are paired within a file by
name, kind and signature; a symbol moved to another file reads as removed and added, and a nested
symbol is not told apart from a same-named one in another container. The Rust library exposes it as
`Workspace::symbol_diff`, and `Workspace::outline_at(rev, path)` returns a file's outline at a
revision. None of the five has an MCP tool.

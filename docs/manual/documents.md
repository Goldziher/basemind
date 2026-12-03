# Documents

The code map holds code only. Prose, data and config files (Markdown, reStructuredText, CSV, JSON,
YAML, TOML, XML, INI and the like) and binary documents (PDF, Office, HTML, email, notebooks) form
the document tier: a scan extracts and chunks them, and `docs_search` ranks the passages by meaning
and by words, then cites each hit (path, pages, section, lines).

| Question | MCP call | CLI |
|---|---|---|
| Where is a topic discussed? | `docs_search {"query":"how releases are versioned"}` | `basemind docs search "how releases are versioned"` |
| Only PDFs | `docs_search {"query":"…","format":"pdf"}` | `basemind docs search "…" --format pdf` |
| Only under a directory | `docs_search {"query":"…","path":"docs/"}` | `basemind docs search "…" --path docs/` |
| Only paths matching a glob | `docs_search {"query":"…","path":"docs/**/*.md"}` | `basemind docs search "…" --path "docs/**/*.md"` |
| One exact MIME type | `docs_search {"query":"…","mime_type":"application/pdf"}` | `basemind docs search "…" --mime-type application/pdf` |
| Documents with a keyword | `docs_search {"query":"…","keywords":"rate limit"}` | `basemind docs search "…" --keywords "rate limit"` |
| Documents naming a person | `docs_search {"query":"…","entity":"PERSON"}` | `basemind docs search "…" --entity PERSON` |

The hidden `memory documents` command is the same search under its earlier name.

## Contracts

- `docs_search` needs a build with the `documents` feature (the release binary has it); without it
  the call is an error naming the feature. Documents must be scanned first: `basemind scan`.
- `format` is one of `pdf`, `office`, `html`, `markdown`, `email`, `notebook`, `text`, `other`.
  `path` is a repository-relative prefix, or a glob over the whole path when it holds `*`, as in
  the code tools. Filters apply before ranking.
- `keywords` are whole keywords, comma-separated, any one matching, matched against the phrases the
  extractor stored: `flood response` matches a document whose keyword is `flood response`, `flood`
  does not. `entity` keeps chunks naming an entity of that category and needs a build with
  named-entity recognition. Both read what a scan extracted and both extractors are off by default:
  set `[documents.keywords] enabled = true` and `[documents.ner] enabled = true`, then rescan.
  With the extractor off, or an `entity` category the extractor never emits (the call lists the
  accepted ones), the filter is an error, not an empty result.
- Plain text, logs, CSV, JSON, YAML and TOML are chunked from the file itself, so every hit cites
  its lines. `code_grep` still searches them as text and `find_files` still lists them.
- Structured data (JSON, JSON Lines, YAML, TOML, CSV, TSV, XML) is not embedded by default: it is
  ranked by its words, not by meaning. `[documents] embed_exclude` holds that default list; setting
  it replaces the list, so `embed_exclude = []` embeds those formats too.
- Tests and test data stay out of the document tier by default. Test code under a test path
  (`tests/`, `test_*/`, `*_tests/`, `__mocks__/`, `*_test.*`, `*.spec.*` and the rest of
  `[scan] test_globs`) stays in the code map, marked as test, and is never embedded. Test data
  (`test_data/`, `testdata/`, `*_test_data/`, `__snapshots__/`, `golden/`, `*.snap`, and the JSON,
  YAML, CSV, XML and text files under a test, fixture or mock directory) is only listed
  (`[scan] list_only`): `find_files` lists it, nothing extracts, chunks, indexes or embeds it. A
  `!pattern` entry in those lists re-includes a path.
- Structured data certain to pass `[documents] max_chunks_per_document` (at least
  `max_characters` × (`max_chunks_per_document` + 1) bytes) is skipped before it is read, as too
  large, instead of being chunked and indexed without vectors.
- Archives (`.zip`, `.tar`, …) are never extracted. Which files become documents, the embedding
  model and the size and time limits are set in the `[documents]` table of `basemind.toml`.

## Embedding tiers

`[documents] embedding_preset` picks the embedding tier. The default is the ONNX `balanced` preset, which downloads its model on first use. `static-hash` is a built-in tier that embeds in process with a deterministic hashing backend: no model file, no network, and weaker semantic recall than an ONNX preset. Vectors carry the tier in their model key, so changing the preset (or a static backend's version) re-embeds the index on the next scan instead of mixing vector spaces.

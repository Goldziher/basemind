# Documents helper

The `documents` component extracts the text of a document so the core can cut it into chunks. It
covers Markdown, plain text and Jupyter notebooks today.

## Install

Run the component installer before the first scan:

```bash
basemind component install documents
```

The installer verifies the archive against `components.lock.json` before the binary runs.

## Scope

| Format | Extensions | Extractor |
|---|---|---|
| Markdown | `.md`, `.markdown` | xberg, rendered to Markdown |
| Plain text | `.txt`, `.log` | the file itself |
| Notebook | `.ipynb` | xberg's notebook extractor |

A file outside the table is declined, and the core's built-in extractor answers it.

## Notes

Research &amp; development notes stay literal in a fenced block:

```text
R&amp;D is literal here.
```

- one item
- another item

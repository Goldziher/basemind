# Network access

basemind indexes and answers locally, but it downloads some files on first use: its own binary
(through an installer or the plugin launcher), tree-sitter grammars and Hugging Face models. This
page lists every outbound host, what triggers each fetch, and how to redirect it or turn it off.
Nothing else leaves the machine: the daemon listens on a local socket or named pipe, and on loopback
only for the HTTP front-end (`BASEMIND_ALLOW_HTTP`). Git history is read from the local repository;
basemind never fetches.

## Outbound hosts

| What | Host | Triggered by | Redirect | Turn off |
|---|---|---|---|---|
| Plugin launcher binary | `github.com/Goldziher/basemind/releases/download/` (redirects to GitHub's release asset storage) | First launch of a plugin version with no matching binary in `~/.cache/basemind/versions/` | `BASEMIND_RELEASE_BASE_URL` | `BASEMIND_OFFLINE=1`, or `BASEMIND_BIN` |
| Launcher release-window fallback | `github.com/Goldziher/basemind/releases/latest`, `api.github.com/repos/Goldziher/basemind/releases` | The pinned release cannot be downloaded, and no mirror is set | none | `BASEMIND_RELEASE_BASE_URL`, `BASEMIND_OFFLINE=1`, or `BASEMIND_BIN` |
| npm package binary | `github.com/Goldziher/basemind/releases/download/` | `postinstall` (`npm-package/install.js`), and the first run of `bin/basemind.js` when the binary is missing | none | install the program another way |
| pip package binary | `github.com/Goldziher/basemind/releases/download/` | The first run of the `basemind` wrapper for a version | none | `BASEMIND_BINARY` |
| Tree-sitter grammars | `github.com/xberg-io/tree-sitter-language-pack/releases/download/` (the manifest `parsers.json`, then the bundles it names) | The first scan, `basemind lang install`, a file in a language whose grammar is not cached, a `[languages.<name>] preload` | `TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL` (`https://` or `file://`) | `BASEMIND_OFFLINE=1`, or `BASEMIND_GRAMMAR_OFFLINE=1` |
| Embedding models | `huggingface.co` (redirects to Hugging Face's file storage) | The first document, memory or semantic code-search embedding with a preset that is not cached | `HF_ENDPOINT` | `BASEMIND_OFFLINE=1`, or `HF_HUB_OFFLINE=1` |
| Reranker model | `huggingface.co` | The first reranked search with a preset that is not cached | `HF_ENDPOINT` | `BASEMIND_OFFLINE=1`, or `HF_HUB_OFFLINE=1` |
| Tokenizer | `huggingface.co` | The first real token count (`basemind admin tokens`, savings telemetry) in a build with the `tokenizer` feature or an installed `semantic` component | `HF_ENDPOINT` | `BASEMIND_OFFLINE=1`, or `HF_HUB_OFFLINE=1` |
| Component helpers | `github.com/Goldziher/basemind/releases/download/` (each component is an alef archive beside the release) | A scan that needs a missing component, or an explicit `basemind component install`; never a list, a status, `doctor` or an MCP query | `BASEMIND_RELEASE_BASE_URL` | `BASEMIND_OFFLINE=1` or `BASEMIND_COMPONENT_STORE` |

The launcher downloads with `curl` (else `wget`) and the pip wrapper with Python's `urllib`; both
honour `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY`. The npm installer does not read the proxy
variables yet. The Hugging Face client reads `HTTPS_PROXY` too.

Models are cached under `BASEMIND_MODEL_CACHE_DIR` (else `HF_HUB_CACHE`, else `$HF_HOME/hub`, else the platform's Hugging Face
cache) and grammars under `TREE_SITTER_LANGUAGE_PACK_CACHE_DIR` (else the data home). Each is
downloaded once per cache.

Grammar bundles are also checked against a hash pinned in the basemind release when it lists one for
the platform: a manifest that names another hash is refused before the bundle is fetched.
`TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL` replaces the manifest and turns the pin off for it;
`basemind lang list` names a non-default manifest.

## Offline mode

`BASEMIND_OFFLINE=1` turns every download above off at runtime, for the basemind process that reads it
and the daemon it starts, except the npm and pip installers, which run before basemind does and still
download a binary that is not cached. A scan forwarded to a daemon that is already running follows
that daemon's own environment, not the CLI's: a daemon started online can still download an uncached
grammar for it, so start the daemon with the variable set (`basemind comms stop`, then run again). `1`, `true`, `yes` or `on` turns it on and `0`, `false`, `no` or `off` leaves it
off, in any case; any other value stops basemind and the launcher with an error naming the variable. basemind exports `HF_HUB_OFFLINE=1` to the Hugging Face client, for its own
process and the daemon it starts. A grammar, model or binary missing from its cache is then an error
that names it:

- the launcher names the release archive and where it expects the binary, and runs a cached binary
  of the pinned minor when it has one;
- a scan or `basemind lang install` names the missing grammars and the cache to copy them into;
- an embedding or a rerank names the model, its repository and the model cache it looked in, with the
  `basemind models prefetch` flag that fetches it; the document or code-search tier reports itself
  unavailable while the rest of the index works. The refusal comes from basemind's own look at the
  cache before the model client runs, so no connection is attempted. `BASEMIND_OFFLINE`,
  `HF_HUB_OFFLINE` and `HUGGINGFACE_HUB_OFFLINE` all set it. A library user sets
  `EngineConfig::models.offline` (and `models.cache_dir`) instead of the environment;
- `basemind models prefetch` itself is refused while offline, since it exists to download.

On a connected machine, run `basemind lang install` from the checkout you intend to scan. It fetches
the bootstrap grammars and the TOML and INI grammars used by files such as `pyproject.toml` and
`setup.cfg`. Other grammars are fetched on first use. To include them in the offline cache ahead of
time, set `preload = true` under their `[languages.<name>]` entries in `basemind.toml` before running
`basemind lang install`.

To prepare a machine for offline use, build a bundle on a connected machine and install it there
(see below), or copy the caches by hand: `~/.cache/basemind/versions/`, the grammar cache that
`basemind lang list` prints, and the model and tokenizer caches.

### Bundle a connected machine for an offline one

`basemind component bundle` writes one file that carries everything the network would have
supplied: the component archives the lock names, the lock itself, and, when asked, model files,
Tesseract trained data and the tree-sitter grammar libraries. `basemind component install --offline
--from <bundle>` verifies all of it before it writes anything.

```sh
# connected machine
basemind component bundle --out basemind-bundle.tar --all \
  --with-models balanced --with-tessdata eng --with-grammars
# air-gapped machine
basemind component install --offline --from basemind-bundle.tar
```

The bundle is a plain tar carrying `bundle.json` (schema version, tool version, triples, and each
entry's archive path, size and SHA-256), `components.lock.json`, the component archives, and the
data files when asked. It is deterministic: a second build over the same inputs writes the same
bytes. `--triple` selects the platforms to carry (the host by default), `--components` the
components (the repository's `[components]` set by default), and `--all` every component the lock
lists for those triples.

`install --from` takes a lock file as before and now also a bundle. For a bundle it verifies, before
the first write, the manifest schema, every entry's path (an absolute path or one with a `..` is
refused), size and SHA-256, and each archive's pairing with the lock it carries; then each archive
goes through alef's install path, which checks its manifest, identity and Ed25519 signature before
its object directory is published. The lock is verified against the keys embedded in this basemind
when the embedded lock holds any, and against its own keys in a bootstrap build. A modified byte
anywhere fails the command naming the entry and leaves every cache as it was. Model files land in
the model cache, trained data in the tessdata directory and grammar libraries in the grammar cache;
a grammar bundle records the `tree-sitter-language-pack` version it was built with and is refused by
another version. On macOS the written files have `com.apple.quarantine` cleared after the verified
unpack, so a bundle carried through a browser on the building machine still loads.

A bundle is the offline path for components, models and grammars. The binary itself is still the
launcher's or the package manager's job: install it on the offline machine and point `BASEMIND_BIN`
at it. Copying the caches by hand, as described above, remains the fallback when you cannot run
`component bundle` on the connected machine.

### Prefetch the models

`basemind models prefetch` downloads the models without a scan or a search, and `basemind models list`
shows the presets a build can fetch. On a connected machine:

```sh
export BASEMIND_MODEL_CACHE_DIR=/srv/basemind/models
export BASEMIND_TOKENIZER_CACHE_DIR=/srv/basemind/tokenizers
basemind lang install
basemind models list
export BASEMIND_TESSDATA_DIR=/srv/basemind/tessdata
basemind models prefetch --embedding balanced --reranker bge-reranker-base --tokenizer --ocr eng
```

With no flag, `prefetch` fetches the embedding preset, reranker preset, tokenizer and OCR trained data
of a default configuration. `--ocr eng` (`documents-ocr` builds) downloads `eng.traineddata`, checked
against a pinned SHA-256 and size, into `BASEMIND_TESSDATA_DIR` when set. A file already there that is
not the pin is moved aside as `eng.traineddata.unverified` and replaced; a download whose hash does not
match the pin is never published. Copy the directories (and the grammar cache) to the offline machine,
set the same variables there, and run with `BASEMIND_OFFLINE=1`. The model cache directory is
`BASEMIND_MODEL_CACHE_DIR`, the root of the Hugging Face layout (`models--<org>--<repo>/snapshots/`);
a cache that holds the model there is used with no network, and nothing is written to the client's
default location.

`BASEMIND_TOKENIZER_CACHE_DIR` is exported to the Hugging Face client as `HF_HUB_CACHE`, because the
tokenizer download takes no directory of its own. A model uses `BASEMIND_MODEL_CACHE_DIR` when it is
set; without it, a model follows `HF_HUB_CACHE` and so lands beside the tokenizer.

## Release mirror

Behind a proxy that blocks github.com, set `BASEMIND_RELEASE_BASE_URL` to a mirror of the release
downloads: an `https://` URL, a `file:///` URL, or an `http://` URL on a loopback host (plain HTTP to
another host is refused, since it would let a network attacker replace the archive and its checksums
together). The mirror keeps GitHub's layout under its base, one directory per release:

```text
<base>/v0.35.0/basemind-aarch64-apple-darwin.tar.gz
<base>/v0.35.0/basemind-aarch64-unknown-linux-gnu.tar.gz
<base>/v0.35.0/basemind-x86_64-unknown-linux-gnu.tar.gz
<base>/v0.35.0/basemind-x86_64-pc-windows-msvc.zip
<base>/v0.35.0/basemind_0.35.0_checksums.txt
```

Copy the files unchanged from the GitHub release. The launcher downloads the archive and the
checksums file from the mirror and installs nothing whose SHA-256 does not match. It asks GitHub for
nothing while a mirror is set, so it cannot fall back to another release of the same minor when the
mirror lacks the pinned one; a cached binary of that minor still serves. On a machine with no network
at all, install the binary yourself and set `BASEMIND_BIN` to it.

## Component downloads

Engine components are alef sidecars (ADR-0063). Their archives are downloaded only by a scan that
needs a missing component, or by an explicit `basemind component install <name>`; listing, status,
`doctor` and every MCP query read the cache and never fetch. Each archive is verified against the
embedded `components.lock.json` — its size and SHA-256 before it is unpacked, then its manifest
digest, identity and Ed25519 signature before it is moved into the cache — and an archive with a
symlink, a special file or a path outside its own directory is refused.

The same `BASEMIND_RELEASE_BASE_URL` mirror serves component archives under GitHub's layout, so a
mirror keeps the core archive and its components together:

```text
<base>/v0.35.0/basemind-aarch64-apple-darwin.tar.gz
<base>/v0.35.0/<component>-aarch64-apple-darwin.tar.gz
```

Verified components live under `<data home>/components/sha256/<archive digest>/`, in directories only
the current user can write; a copy is reused across releases and collected by last use.
`BASEMIND_COMPONENT_CACHE` moves that root. `BASEMIND_COMPONENT_STORE` is a `PATH`-like list of
read-only stores searched first — an image build seeds them as root and the service verifies each
copy once per process, on first use, so a damaged store copy is reported as corrupt and never replaced from the
network. A store (or the directory above it) another user could write is refused.

`BASEMIND_OFFLINE=1` refuses a missing component with a message naming it and
`basemind component install <name>`; a `file://` mirror or a store still serves, because both are
local. `basemind component bundle` builds the file that install needs, and
`basemind component install --offline --from <bundle>` writes nothing until the whole bundle has been
verified — see "Offline mode" above.

## How a component runs

A component is an alef stdio sidecar (ADR-0063). The supervisor spawns one child per component, on
first need, from the verified object directory under `<data home>/components/sha256/<digest>/`, and
stops it again when it has gone unused for its idle window (300 s by default), when the scan or the
daemon ends, or when its restart budget is spent.

The child gets a cleared environment: alef's fixed allowlist (`PATH`, `HOME`, `USER`, `LOGNAME`,
`TMPDIR`, `TEMP`, `TMP`, `TZ`, `LANG`, `LANGUAGE`, `LC_*`, and on Windows `SYSTEMROOT`, `WINDIR`,
`SYSTEMDRIVE`, `USERPROFILE`, `PATHEXT`, `COMSPEC`), plus `ALEF_STDIO_PROTOCOLS=1,2` and any names
the host passes through. Its working directory is the verified object directory, never the scanned
repository; stdin and stdout carry frames only. The child's stderr is inherited, so a helper's
diagnostics go to the daemon's or the scan's stderr — the pinned alef release has no option to
redirect it into a per-component log.

Each helper call carries a batch: at most 256 files or 8 MiB of content, up to `max_in_flight`
calls in flight, and the batch's `threads` field tells the helper how many workers the host grants
it so the two do not oversubscribe the machine. A call that misses its deadline (120 s by default)
is cancelled the only way the protocol allows: the child is killed and the next call respawns it
within the restart budget (2 crashes per scan by default; past it the component degrades as
`unavailable`). A helper that passes its per-component resident-set ceiling is killed too, its
files degrade with `memory`, and the next call starts a fresh child.

A daemon that owns a supervisor reaps every helper when it stops, and a scan reaps them when its
resolve pass is done; the CLI and daemon wiring is part of the component configuration work that
follows the registry and host layers.

## Compiled in but unused

The release build enables lancedb's `remote` feature, which links an HTTP and gRPC client (`tonic`,
`arrow-flight`, `reqwest`). Nothing in basemind calls it: lancedb 0.41 does not compile its error
type without that feature. The vector store is always opened on a local path.

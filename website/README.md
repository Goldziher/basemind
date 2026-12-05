# basemind docs site

The [basemind.ai](https://basemind.ai) documentation site — built with
[Astro Starlight](https://starlight.astro.build) and deployed to GitHub Pages by
`.github/workflows/docs.yaml`.

## Develop

```bash
pnpm install
pnpm run dev      # local dev server at http://localhost:4321
pnpm run build    # static build into ./dist
pnpm run preview  # serve the built site
```

## Layout

- `src/content/docs/**`: the documentation pages (Markdown / MDX).
- `astro.config.mjs`: site config, sidebar, and the `starlight-llms-txt` plugin (generates
  `/llms.txt`, `/llms-small.txt`, `/llms-full.txt` and a custom set for the manual).
- `src/styles/custom.css`: brand theme.
- `public/CNAME`: the custom domain (`basemind.ai`).

## Content sources

Most pages are written for the site. These are copies of repository text and must change with it:

| Pages | Source |
|---|---|
| `manual/*.md`, `reference/environment.md`, `reference/deployment.md`, `reference/observability.mdx`, `start/uninstall.mdx` | `docs/manual/*.md`, which the binary compiles in (`basemind manual <topic>`). Each page is the source text without its title, under a frontmatter block and a line naming the topic. Edit `docs/manual/` first, then copy the change. |
| `reference/embedding.md` | `docs/embedding.md` and the `basemind-engine`, `basemind-engine-tower` and `basemind-agents` crate READMEs. |
| `reference/cargo-features.md`, the table in `reference/configuration.mdx` | The `[features]` tables of `Cargo.toml` and `crates/basemind-engine/Cargo.toml`. |
| `reference/mcp-tools.mdx` | `src/mcp/types_tools.rs`, `src/mcp/prompts.rs`, `src/mcp/completions.rs` and `src/mcp/resources.rs`. |
| `capabilities/analysis-commands.md` | The CLI help sources in `src/cli/help_code.rs` and the CLI-only table in `src/mcp/cli_only.rs`. |
| Everything else | The repo `README.md`, `docs/ARCHITECTURE.md`, and the `skills/` SKILL files. |

The repo-root `llms.txt` is the hand-curated project map; keep it in step with the sidebar when a
page is added. The site build fails on a broken internal link or anchor
(`starlight-links-validator`), so use root-relative links to existing slugs
(`/reference/cli/`, with the trailing slash).

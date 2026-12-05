// @ts-check
import { defineConfig } from "astro/config";
import starlight from "@astrojs/starlight";
import starlightLinksValidator from "starlight-links-validator";
import starlightLlmsTxt from "starlight-llms-txt";

export default defineConfig({
  site: "https://basemind.ai",
  integrations: [
    starlight({
      title: "basemind",
      description:
        "Coding agents ask a local index of your code, git history, documents and memory over MCP " +
        "or the CLI, get paths and lines instead of reading files, and coordinate in shared threads.",
      logo: {
        src: "./src/assets/logo.svg",
        alt: "basemind",
        replacesTitle: true,
      },
      favicon: "/favicon.svg",
      lastUpdated: true,
      customCss: ["./src/styles/custom.css"],
      social: [{ icon: "github", label: "GitHub", href: "https://github.com/Goldziher/basemind" }],
      editLink: {
        baseUrl: "https://github.com/Goldziher/basemind/edit/main/website/",
      },
      head: [
        { tag: "link", attrs: { rel: "icon", href: "/favicon.ico", sizes: "48x48" } },
        { tag: "link", attrs: { rel: "icon", type: "image/png", sizes: "32x32", href: "/favicon-32.png" } },
        { tag: "link", attrs: { rel: "icon", type: "image/png", sizes: "48x48", href: "/favicon-48.png" } },
        { tag: "link", attrs: { rel: "apple-touch-icon", sizes: "180x180", href: "/apple-touch-icon.png" } },
        { tag: "link", attrs: { rel: "manifest", href: "/site.webmanifest" } },
        {
          tag: "link",
          attrs: { rel: "alternate", type: "text/plain", href: "/llms.txt", title: "basemind llms.txt" },
        },
        { tag: "meta", attrs: { name: "theme-color", content: "#080b13" } },
        { tag: "meta", attrs: { name: "author", content: "Na'aman Hirschfeld" } },
        {
          tag: "meta",
          attrs: {
            name: "keywords",
            content:
              "basemind, MCP, Model Context Protocol, coding agents, code search, code index, tree-sitter, git history, semantic search, agent memory, Claude Code, Codex, Cursor, OpenCode",
          },
        },
        { tag: "meta", attrs: { property: "og:site_name", content: "basemind" } },
        { tag: "meta", attrs: { property: "og:type", content: "website" } },
        { tag: "meta", attrs: { property: "og:locale", content: "en_US" } },
        { tag: "meta", attrs: { property: "og:image", content: "https://basemind.ai/og.png" } },
        { tag: "meta", attrs: { property: "og:image:width", content: "1280" } },
        { tag: "meta", attrs: { property: "og:image:height", content: "640" } },
        {
          tag: "meta",
          attrs: {
            property: "og:image:alt",
            content: "basemind: the context and communication layer for coding agents",
          },
        },
        { tag: "meta", attrs: { name: "twitter:card", content: "summary_large_image" } },
        { tag: "meta", attrs: { name: "twitter:image", content: "https://basemind.ai/og.png" } },
        {
          tag: "meta",
          attrs: {
            name: "twitter:image:alt",
            content: "basemind: the context and communication layer for coding agents",
          },
        },
        {
          // Structured data: names the site and gives search engines the square logo to show beside results.
          tag: "script",
          attrs: { type: "application/ld+json" },
          content: JSON.stringify({
            "@context": "https://schema.org",
            "@graph": [
              {
                "@type": "WebSite",
                "@id": "https://basemind.ai/#website",
                url: "https://basemind.ai/",
                name: "basemind",
                alternateName: "basemind.ai",
                description:
                  "The context and communication layer for coding agents: a local index of code, git history, documents and memory served over MCP and a CLI.",
                inLanguage: "en",
                publisher: { "@id": "https://basemind.ai/#organization" },
              },
              {
                "@type": "Organization",
                "@id": "https://basemind.ai/#organization",
                name: "basemind",
                url: "https://basemind.ai/",
                logo: {
                  "@type": "ImageObject",
                  url: "https://basemind.ai/icon-512.png",
                  width: 512,
                  height: 512,
                },
                sameAs: ["https://github.com/Goldziher/basemind"],
              },
              {
                "@type": "SoftwareApplication",
                "@id": "https://basemind.ai/#software",
                name: "basemind",
                url: "https://basemind.ai/",
                applicationCategory: "DeveloperApplication",
                operatingSystem: "macOS, Linux, Windows",
                image: "https://basemind.ai/og.png",
                license: "https://github.com/Goldziher/basemind/blob/main/LICENSE",
                codeRepository: "https://github.com/Goldziher/basemind",
                offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
              },
            ],
          }),
        },
      ],
      plugins: [
        // Fails the build on a broken internal link or anchor.
        starlightLinksValidator(),
        starlightLlmsTxt({
          exclude: [
            "reference/cli",
            "reference/configuration",
            "reference/architecture",
            "reference/performance",
            "reference/memory",
            "reference/evaluation",
          ],
          promote: ["index*", "start/**", "concepts/**"],
          demote: ["manual/**"],
          customSets: [
            {
              label: "Manual",
              paths: ["manual/**"],
              description:
                "The offline manual compiled into the binary (`basemind manual <topic>`): code navigation, " +
                "git, resolution, paging, budgets, indexing, setup, exit codes, troubleshooting, tracing and profiling.",
            },
          ],
          minify: { collapseCodeBlocks: true },
          details:
            "Operating rule: basemind first, shell/grep/git fallback — prefer its MCP tools " +
            "over reading files, over grep, and over naked git. Curated project map: " +
            "https://github.com/Goldziher/basemind/blob/main/llms.txt",
        }),
      ],
      sidebar: [
        {
          label: "Start here",
          items: [
            { label: "Introduction", slug: "start/introduction" },
            { label: "Installation", slug: "start/installation" },
            { label: "Quickstart", slug: "start/quickstart" },
            { label: "Upgrading", slug: "start/upgrading" },
            { label: "Data and uninstall", slug: "start/uninstall" },
          ],
        },
        {
          label: "Concepts",
          items: [
            { label: "How it works", slug: "concepts/how-it-works" },
            { label: "Token economy", slug: "concepts/token-economy" },
            { label: "Shared memory", slug: "concepts/memory" },
            { label: "Agent comms", slug: "concepts/agent-comms" },
          ],
        },
        {
          label: "Capabilities",
          items: [
            { label: "Code intelligence", slug: "capabilities/code-intelligence" },
            { label: "Git intelligence", slug: "capabilities/git-intelligence" },
            { label: "Analysis commands", slug: "capabilities/analysis-commands" },
            { label: "Document search", slug: "capabilities/document-search" },
            { label: "Semantic code search", slug: "capabilities/code-search" },
          ],
        },
        {
          label: "Reference",
          items: [
            { label: "MCP tools", slug: "reference/mcp-tools" },
            { label: "CLI", slug: "reference/cli" },
            { label: "Configuration", slug: "reference/configuration" },
            { label: "Environment variables", slug: "reference/environment" },
            { label: "Cargo features", slug: "reference/cargo-features" },
            { label: "Deployment", slug: "reference/deployment" },
            { label: "Embedding basemind-engine", slug: "reference/embedding" },
            { label: "Architecture", slug: "reference/architecture" },
            { label: "Performance", slug: "reference/performance" },
            { label: "Memory and resources", slug: "reference/memory" },
            { label: "Observability", slug: "reference/observability" },
            { label: "Evaluation", slug: "reference/evaluation" },
          ],
        },
        {
          label: "Manual",
          collapsed: true,
          items: [
            { label: "Overview", slug: "manual" },
            { label: "Code navigation", slug: "manual/code" },
            { label: "Reference resolution", slug: "manual/resolution" },
            { label: "Git history", slug: "manual/git" },
            { label: "Document search", slug: "manual/documents" },
            { label: "Agent messaging", slug: "manual/agents" },
            { label: "Indexing and freshness", slug: "manual/indexing" },
            { label: "Paging and budgets", slug: "manual/paging" },
            { label: "Tool call budgets", slug: "manual/tool-call-budgets" },
            { label: "Using the CLI from a script", slug: "manual/cli" },
            { label: "Setup", slug: "manual/setup" },
            { label: "Exit codes", slug: "manual/exit-codes" },
            { label: "Troubleshooting", slug: "manual/troubleshooting" },
            { label: "Tracing spans", slug: "manual/tracing" },
            { label: "Profiling a scan", slug: "manual/profiling" },
            { label: "Chrome trace file", slug: "manual/trace-file" },
            { label: "Worktree seeding", slug: "manual/worktree-seed" },
          ],
        },
      ],
    }),
  ],
});

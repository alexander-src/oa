# oa-agents

Zero-dependency npm launcher for [oa](https://github.com/alexander-src/oa). Downloads the matching prebuilt Rust binary from GitHub Releases, verifies `SHA256SUMS.txt` with `node:crypto`, caches it under `~/.cache/oa-agents/`, and forwards all CLI arguments.

## Usage

```bash
# Register oa MCP server + SKILL.md in Claude Code, Cursor, Codex, Gemini CLI, and Antigravity
npx oa-agents setup

# Run the 1-second self-contained guardrail demo
npx oa-agents demo

# Compare two revisions with interleaved A/B timing and output equivalence
npx oa-agents compare --git main --bench "cargo run --release" --check-output --markdown
```

Supports Linux (`x64`, `arm64`), macOS (`arm64`, `x64`), and Windows (`x64`).

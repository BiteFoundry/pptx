# Contributor guide

Describe pptx v0.6.0 as an ISO/IEC 29500 terminal presentation studio for `.pptx` and `.pptm`.
Keep third-party brands out of titles and descriptions.

- Keep the 37 operations (13 reads and 24 writes) in `src/api/schemas.rs`. Require strict root and nested schemas. Exercise CLI, HTTP, stdio MCP and Streamable HTTP MCP in `tests/app_contract.rs`.
- MCP publishes 7 tools. Keep their ops, one per action, in `src/mcp/catalog.rs`, use snake_case names, and keep `tools/list` within 6,500 characters.
- Resolve file arguments through `ops::PathScope`. Keep save policy, external change detection and part-delta history in `DeckSession`. Use the pinned presentation and workbook engines for package edits.
- Check the shared kit before adding runtime or transport code. Keep the theme dependency unified, a single `resvg`, `usvg` and `tiny-skia` version (the one `krilla-svg` uses), and the runtime tree free of `ironcalc`.
- Exercise direct edits, F5 playback, F6 view switches, review and PDF, PNG and Markdown exports in the integration suite. Use a private `PPTX_DATA_DIR` for SQLite FTS5 and Quick Open tests. Read-only operations must never create `index.db`.
- Pin workflow actions to full commit SHAs and minimize permissions. Change the version in `Cargo.toml` and run `node scripts/sync-version.mjs`. Use Conventional Commits.

## Before committing

Set `PPTX_TEST_TIKTOKEN_PYTHON` to an interpreter with tiktoken to check the `o200k_base` budgets.
The last two commands should produce no matches.

```powershell
cargo fmt --all -- --check
cargo check --locked --all-targets
cargo check --locked --no-default-features --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --no-default-features --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --doc
cargo deny check
cargo machete
node scripts/sync-version.mjs --check
node scripts/verify-glibc.mjs --self-test
cargo tree -i bitefoundry-theme
cargo tree -d -e normal --prefix none | Select-String -Pattern "^(resvg|usvg|tiny-skia) "
cargo tree -e normal --prefix none | Select-String -Pattern "ironcalc"
```

For visual review, set `DEMO_PIXEL_DIR` outside the repository and run `cargo run --locked --example studio_capture` once per `DEMO_THEME_MODE` (`dark` and `light`).

# Contributor guide

- Keep `src/api/schemas.rs` as the common operation catalog for CLI, HTTP and MCP. Require strict root and nested schemas. Exercise all transports in `tests/app_contract.rs`.
- Resolve file arguments with `ops::PathScope`. Keep save policy and part-delta history in `DeckSession`. Use the pinned presentation and workbook engines for package edits.
- Check the shared kit before adding runtime or transport code. Keep the presentation workspace free of rendering and calculation dependencies for v0.1.0.
- Describe the product as an ISO/IEC 29500 presentation workspace. Keep third-party brands out of titles and descriptions.
- Pin workflow actions to full commit SHAs and minimize permissions. Change the version in Cargo.toml and run `node scripts/sync-version.mjs`.
- Use Conventional Commits. Before committing, run formatting, checks and Clippy with warnings denied (both default and no default features), all-target and doc tests, cargo deny, cargo machete, the version check and the GLIBC self-test.

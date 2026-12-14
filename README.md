# pptx

Version 0.3.0 is a terminal presentation studio for ISO/IEC 29500 files (`.pptx` and `.pptm`).
Edit slides interactively or use the same 37 operations from the CLI, HTTP and both MCP transports.

## Start Slide Studio

Install the local checkout with `cargo install --locked --path .`. Run `pptx` for a blank deck,
`pptx review.pptx` to open a file, or `pptx open review.pptx --text-ui` for text view.
Use `--ko` for Korean menus and input.

| Task | Controls |
| --- | --- |
| Edit a slide | Select a shape and drag to move it. Use a corner or edge to resize and the top handle to rotate. Ctrl+Z undoes one gesture. |
| Edit text | Double-click a shape or press F2. Use F8 to switch input language. Press Enter to commit or Esc to cancel. |
| Edit notes | Shift+F2 opens notes. Enter starts a line and Ctrl+Enter commits. |
| Present | F5 starts from the beginning and Shift+F5 starts at the current slide. Use arrows to navigate, L for the laser pointer, P for presenter information and Esc to exit. |
| Switch views | F6 switches between pixel and text views. During playback it exits the show and switches views. |
| Review | Open Comments or Audit on the Review tab. Ctrl+Shift+P opens the command palette. |
| Save or export | Ctrl+S saves, F12 saves a copy and Ctrl+P opens Print. Tab cycles through print and export formats. |

## Create, check and export

```sh
pptx new review.pptx
pptx shape review.pptx --slide-id 256 --action add --text 'Hello {{team}}' --size-pt 24
pptx fill review.pptx --values '[{"key":"team","value":"Design"}]'
pptx notes review.pptx --action set --slide-id 256 --text 'Ask about the prototype.'
pptx import-markdown review.pptx --markdown-path agenda.md
pptx audit review.pptx --json
pptx export review.pptx --format pdf --layout notes --output-path review.pdf
pptx export review.pptx --format png --dpi 150 --output-path frames
pptx export review.pptx --format markdown --output-path script.md
```

Markdown headings start slides and blockquotes supply speaker notes. Import appends slides.
Vector PDF layouts are `deck`, `notes`, `handout2`, `handout4` and `handout6`.
PNG export stages the whole set before publishing `slide-001.png`, `slide-002.png` and so on.
Use `--overwrite` to replace existing exports. A failed batch rolls back files already published.
Markdown export includes slide text, tables, chart labels and notes.

The seven audit checks cover missing alternative text, unresolved tokens, empty slides,
missing notes, off-slide shapes, low text contrast and text overflow.

## Quick Open and search

```sh
pptx index .
pptx search . --query prototype --json
pptx open review.pptx --root .
```

Press Ctrl+O in a saved pixel view, type a filename or slide text, then press Enter to open the match.
Quick Open combines fuzzy filename matching with SQLite FTS5 content search. Rerun `index` to refresh
changed files. Set `PPTX_DATA_DIR` to choose the directory for `index.db`. Read-only search returns
no matches if the database is absent and leaves it absent. Use `find` to search one deck directly.

## Automation

```sh
pptx new forecast.pptx
pptx edit forecast.pptx --edits '[{"op":"slide","action":"add"},{"op":"notes","action":"set","slide_id":257,"text":"Forecast"}]'
pptx chart forecast.pptx --action upsert --slide-id 257 --kind line --series '[{"name":"Units","categories":["Q1","Q2"],"values":[12,18]}]'
pptx mcp --root . --read-only
pptx serve --host 127.0.0.1 --port 0 --root .
```

Use `outline` to look up stable slide IDs. Indices start at zero. Each command accepts kebab-case
flags or an `--args` JSON object with snake_case keys. Run `pptx <operation> --help` for fields.
Shape offsets and dimensions use EMUs (914400 per inch). Rotation uses 60000ths of a degree.
Updating chart series also updates the embedded workbook.

| Access | Operations |
| --- | --- |
| Read (13) | `info`, `outline`, `get`, `find`, `audit`, `list-layouts`, `list-themes`, `list-comments`, `list-charts`, `list-media`, `list-sections`, `slide-preview`, `search` |
| Write (24) | `new`, `edit`, `slide`, `shape`, `text`, `group`, `align`, `connector`, `picture`, `table`, `chart`, `notes`, `comment`, `hyperlink`, `section`, `transition`, `theme`, `replace`, `fill`, `sanitize`, `import-markdown`, `export`, `print`, `index` |

The loopback server prints its address and bearer token to stderr. Send `Authorization: Bearer <token>`.
All operations accept JSON at `POST /api/<operation>`. Reads also accept query parameters such as
`GET /api/get?path=review.pptx&slide_id=256`. Streamable HTTP at `POST /mcp` and stdio via `pptx mcp`
expose tools named `pptx_<operation>`.

- `--root DIR` confines file arguments to DIR. `--read-only` exposes the 13 reads and blocks writes.
- Printing, sanitizing and deleting a non-empty slide require `--confirm` or `"confirm": true`. An `edit` batch saves once.
- Edits check for external changes before replacing the source. Reopen the changed file or use `--output-path` for a new copy. Signed decks require a distinct destination and `--strip-signatures`. Saving macro-enabled content as `.pptx` requires `--allow-macro-loss` or `--strip-macros`.
- The output budget defaults to 32000 characters. Continue `get` with `next_offset` as `offset`. For split slides also pass `next_char_offset` as `char_offset` and concatenate the `fragment` strings before parsing.

## Local verification

Run `cargo test --locked --all-targets` and `cargo test --locked --doc`. Set `PPTX_TEST_TIKTOKEN_PYTHON`
to an interpreter with tiktoken for exact `o200k_base` measurements. Run `cargo run --locked --example studio_capture`
with `DEMO_THEME_MODE=dark` or `light` and `DEMO_PIXEL_DIR` set to an external directory for 1440×864 captures.
See [AGENTS.md](AGENTS.md) for the full checks.

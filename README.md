# pptx

A pure-Rust terminal presentation studio for ISO/IEC 29500 files (`.pptx` and `.pptm`).
Author, format, present (`F5` slideshow, `P`/`H` Presenter View), audit, and export slide decks interactively—or drive the same 37 typed operations from the CLI, local HTTP API, and 7 MCP tools over `stdio` and Streamable HTTP.

[![BiteFoundry/pptx MCP server](https://glama.ai/mcp/servers/BiteFoundry/pptx/badges/score.svg)](https://glama.ai/mcp/servers/BiteFoundry/pptx)

![pptx Slide Studio Demo](https://bitefoundry.dev/assets/demos/pptx.gif)

## Install & Start Slide Studio

```sh
npm install -g @bitefoundry/pptx
# or Homebrew: brew install bitefoundry/tap/pptx
# or from source: cargo install --locked --path .
```

Run `pptx` to open a fresh **Title Slide** deck with clickable placeholders, `pptx review.pptx` to open an existing presentation, or `pptx open review.pptx --text-ui` for the framed Text View. Pass `--ko` for Korean menus and 2-beolsik IME input.

| Task | Controls |
| --- | --- |
| Author a slide | Click dashed `Click to add title` / `Click to add subtitle` placeholders to type immediately. Use `New slide` (`Ctrl+M` / `Alt+M`) for a Title & Content slide, or open `Layout` / `Design → Themes` galleries. |
| Format shapes & text | Use the grouped **Home** ribbon (`Font`, `Size`, `B`/`I`/`U`, `Text color`, `Bullets`, `Align`, `Shapes`, `Fill`, `Arrange`) or press `Ctrl+1` / click **Format** to open the right-hand Format Shape inspector. Right-click shapes or filmstrip thumbnails for quick actions. |
| Move, resize & rotate | Select a shape and drag to move it, drag corners/edges to resize with 4pt snap guides, or drag the top handle to rotate. Arrow keys nudge (`Shift+Arrow` 1pt); `Ctrl+Z` undoes one gesture. |
| Edit text & tables | Double-click a shape or press `F2` (`Enter` inserts a newline, `Ctrl+Enter` or clicking `[Done]` / outside commits, `Esc` cancels, `Shift+Space` toggles 2-beolsik Hangul IME, `F8` switches UI language). Click any table cell to edit inline and press `Tab` / `Shift+Tab` to move across cells. |
| Edit speaker notes | Click **Speaker Notes** or press `Shift+F2` / `Ctrl+Shift+N`. `Enter` adds a line; click **Save**, click outside, press `Ctrl+S`, or press `Ctrl+Enter` to save (`Esc` cancels). |
| Present (`F5`) | `F5` starts from slide 1, `Shift+F5` starts at the current slide, or launch a **Custom show** from the Slide Show tab. Arrows/wheel navigate click-step builds (`OnClick`/`WithPrev`/`AfterPrev`), `P`/`H` toggles split Presenter View (current slide, next slide thumbnail, scrollable notes, `T` pause / `R` reset timer), `G` opens the slide grid, `L` toggles the laser pointer (links remain clickable), `I`/`C` toggles/clears pen & highlighter ink, `B`/`W` blanks the screen, `?` shows shortcuts, and `Esc`/`Q` closes overlays or exits. Text View renders half-block graphics. |
| Views & layout | `F6` switches between Pixel Studio and framed Text View (with resize/rotate handles, merged table cells, contextual tabs, and Find/Replace). Switch between **Normal**, **Slide Sorter**, **Slide Master** (edit master/layout placeholders and backgrounds), and **Focus** mode from the **View** tab or status bar. Toggle cm/inch **Rulers**, **Gridlines**, draggable **Guides**, **Mouse capture**, and **Selection Pane** (`Alt+F10`, hide/lock/rename/reorder z-order). |
| Sections, Draw & Motion | Group slides into collapsible **Sections** (`View` tab) with `Ctrl`/`Shift` multi-select. Sketch freehand pen/highlighter strokes or erase ink from the **Draw** tab. Configure 57 **Transitions** (including morph and `Apply to all`) and **Animations** (order, trigger, duration, delay) from their tabs/drawers. |
| Themes, media & decks | Use **Design → Theme colors & fonts** for master color/font variants, **Insert → Audio / Video** (with OS player launch in the Format inspector), **File → Merge / Compare / Split deck**, **File → App theme** (live theme picker), and **File → Preferences** (saved next to the index unless `--read-only`). |
| Review & search | Open **Comments**, **Audit**, or **Files** (`Ctrl+O`) from the ribbon or left rail. `Ctrl+F` / `Ctrl+H` find and replace, `F9` shows KeyTips, `F10` reloads an externally changed file, `Ctrl+K` opens the Command Palette, and `F1` opens Help. |
| Save & export | `Ctrl+S` saves, `F12` saves a copy, and `Ctrl+P` opens Export/Print (PDF, PNG, Markdown, Print, HTML, and SVG). |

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

Markdown `#` sets the deck title property, `##` starts each slide, `###` becomes a bold bullet, inline Markdown (`**bold**`, `*italic*`, `` `code` ``, `[links](url)`, `- [x]` checklists) maps to styled runs, and blockquotes supply speaker notes. Import appends slides.
Vector PDF layouts are `deck`, `notes`, `handout2`, `handout3`, `handout4` and `handout6`, with optional `--paper-size` (`letter` / `a4`), `--landscape` and `--skip-hidden`.
PNG export (`--dpi 1..=600`, max 64M px) stages the whole set before publishing `slide-001.png`, `slide-002.png` and so on.
Use `--overwrite` to replace existing exports. A failed batch rolls back files already published.
Also supports self-contained `--format html` (single-file HTML deck) and `--format svg` (per-slide SVG directory).
Markdown export includes slide text, inline formatting, tables, chart data tables, comments and notes.

The seven structural audit checks cover missing alternative text, unresolved tokens, empty slides,
missing notes, off-slide shapes, low text contrast and text overflow; four fidelity checks also report
`unsupported_embedded_font`, `missing_font`, `broken_link` and `fallback_element`.
Two more lists stay out of the `summary` counts. `package_findings` names broken part references
(`broken_part_ref`), even when they keep the slides from opening. `extended_findings` reports content
hidden by later shapes (`z_order_occlusion`), stretched pictures with a `recommended` size
(`picture_aspect_distorted`) and preset adjustments outside their range (`preset_adjust_refused`).

Rendering uses the installed fonts. Pass `--font-dir DIR` or set `BITEFOUNDRY_FONT_DIR` to load the
fonts in a directory as well. Characters that no font has are drawn as empty boxes, and the result
says so once in `warnings` (`missing_glyphs`). Without any font, rendering text fails.

## Quick Open and search

```sh
pptx index .
pptx search . --query prototype --json
pptx open review.pptx --root .
```

Press `Ctrl+O` (or click **Files**) to open the Files drawer, type a filename or slide phrase, and press `Enter` to open the match.
Quick Open combines fuzzy filename matching with SQLite FTS5 content search. Rerun `pptx index .` to refresh changed files.
Set `PPTX_DATA_DIR` to override the default index directory. Read-only search returns no matches if the database is absent and never creates or modifies it. Use `find` to search one deck directly.

## Live collaboration

Studio watches the open file. When another program or an agent saves it, a deck without unsaved edits reloads at
once and keeps the slide, zoom and panels. While you type, drag, or have an item of a drawer in focus, the reload
waits until you finish. With unsaved edits the status bar asks instead: `R` reloads the file, after a question
about the unsaved edits, and `K` keeps your edits. Saving still refuses to overwrite the newer file.

Agents on the same machine can see what you selected and show you a slide or shape:

```json
{"op":"selection","path":"review.pptx"}
{"path":"review.pptx","ops":[{"op":"goto","params":{"slide_id":257,"shape_id":4}}]}
```

The first is a `pptx_inspect` call and returns the slide ID, shape IDs and their text. The second is a `pptx_edit`
call. It moves the view, saves nothing, and is refused while you edit or while the sorter, master or slideshow is open.
Both need the deck open in Studio from a saved file. Start Studio with `--no-bridge` to turn them off. Reloading keeps working.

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
| CLI-only (5) | `merge`, `split`, `diff`, `core-properties`, `custom-show` (kebab-case flags; `diff` is also a `pptx_inspect` op) |

The loopback server prints its address and bearer token to stderr. Send `Authorization: Bearer <token>`.
All operations accept JSON at `POST /api/<operation>`. Reads also accept query parameters such as
`GET /api/get?path=review.pptx&slide_id=256`.

Streamable HTTP at `POST /mcp` and stdio via `pptx mcp` expose the operations through 7 tools:

| Tool | Use |
| --- | --- |
| `pptx_help` | List ops, or return the schema and a full example for one `op` and `action` |
| `pptx_get` | Read the whole deck in pages, or one slide with `slide_id` |
| `pptx_inspect` | Run one read-only op: `{"op":"find","path":"deck.pptx","params":{"query":"revenue"}}` |
| `pptx_new` | Create a blank deck at `output_path` |
| `pptx_edit` | Apply `ops` in order and save once: `{"path":"deck.pptx","ops":[{"op":"notes","action":"set","params":{"slide_id":256,"text":"Forecast"}}]}` |
| `pptx_export`, `pptx_print` | Export to files, or print with `confirm` |

Over MCP, `slide_preview` returns PNGs with `"inline_image":true`, one per slide of `slide_id` or `slide_ids`, or a
single contact sheet with `"grid":"auto"` or a number of columns. It writes no files. `pptx_export` with
`"format":"png"` takes the same `grid`, which saves one sheet at `output_path`, and `inline_image`.

MCP names use snake_case, such as `list_layouts` and `z_order`. `search` and `index` take `dir`, and `fill` takes a `vars` object. A failed `pptx_edit` leaves the file unchanged and names the zero-based `op_index`.

- `--root DIR` confines file arguments to `DIR`. `--read-only` exposes the 13 reads (`pptx_help`, `pptx_get` and `pptx_inspect` over MCP) and blocks writes and `goto`.
- Printing, sanitizing and deleting a non-empty slide require `--confirm` or `"confirm": true`. An `edit` batch saves once.
- Importing Markdown appends slides. It replaces the first slide of a deck that is still blank and unedited.
- Edits check for external changes before replacing the source. Reopen the changed file or use `--output-path` for a new copy. Signed decks require a distinct destination and `--strip-signatures`. Saving macro-enabled content as `.pptx` requires `--allow-macro-loss` or `--strip-macros`.
- The output budget defaults to 32000 characters. Continue `get` with `next_offset` as `offset`. For split slides also pass `next_char_offset` as `char_offset` and concatenate the `fragment` strings before parsing.

## Security & Privacy

- **Local-only execution**: `pptx` makes zero outbound network requests and sends no telemetry. All rendering, indexing, auditing, and PDF/PNG/HTML/SVG/Markdown exports run offline using local OS fonts and those in `--font-dir`.
- **Local data & deletion**: Running `pptx index` stores a local SQLite FTS5 index at `$XDG_DATA_HOME/pptx-cli/index.db` (`~/.local/share/pptx-cli/index.db` on Linux, `~/Library/Application Support/pptx-cli/index.db` on macOS, `%LOCALAPPDATA%\pptx-cli\index.db` on Windows), and Studio saves UI preferences (such as theme, author, ruler/grid toggles, and default zoom) to `studio-preferences.json` in the same directory; both files are created with `0600` permissions on Unix (saved presentations and exported files also use `0600` permissions on Unix). Override the directory with `PPTX_DATA_DIR`, delete `index.db` (and any `index.db-wal`/`index.db-shm`) to wipe cached index data, or delete `studio-preferences.json` to reset Studio preferences.
- **Loopback HTTP auth**: `pptx serve` binds `127.0.0.1` by default, enforces `Host`/`Origin` CSRF checks, and prints a freshly generated ephemeral bearer token to stderr (never written to disk).
- **Studio bridge**: while a saved deck is open, Studio answers `GET /api/selection` and `POST /api/goto` on a random `127.0.0.1` port, with the same `Host`/`Origin` checks and a new bearer token per file. The port and token are in a `0600` file in a private per-user directory (`$XDG_RUNTIME_DIR/bitefoundry` if set), which Studio removes when it closes the deck. The bridge cannot read or write files. `--no-bridge` turns it off.
- **Privacy sanitization**: `pptx sanitize deck.pptx --doc-props --comments --notes --hidden-slides --thumbnail --confirm` strips document properties (including embedded chart `.xlsx` metadata), comments, notes, hidden slides, and thumbnails on opt-in basis.

## Local verification

Run `cargo test --locked --all-targets` and `cargo test --locked --doc`. Set `PPTX_TEST_TIKTOKEN_PYTHON`
to an interpreter with tiktoken for exact `o200k_base` measurements. Run `cargo run --locked --example studio_capture`
with `DEMO_THEME_MODE=dark` or `light` and `DEMO_PIXEL_DIR` set to an external directory for 1440×864 captures (including Slide Sorter, Slide Master, Selection Pane, Transitions, App Theme Picker, and split Presenter View).
See [AGENTS.md](https://github.com/BiteFoundry/pptx/blob/main/AGENTS.md) for the full checks.

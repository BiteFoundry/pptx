# pptx

A terminal workspace for ISO/IEC 29500 presentations (`.pptx` and `.pptm`).
The same twelve operations run through the CLI, the HTTP API, stdio MCP and Streamable HTTP MCP.
Version 0.1.0 works with files. Running `pptx` or `pptx open [file]` prints the planned v0.2.0 Slide Studio availability.

## Quick start

Build with `cargo build --locked` and run the binary in `target/debug`. To install the local checkout, use `cargo install --locked --path .`.

```sh
pptx new review.pptx
pptx shape review.pptx --slide-id 256 --action add --text 'Hello {{team}}' --size-pt 24
pptx fill review.pptx --values '[{"key":"team","value":"Design"}]'
pptx notes review.pptx --action set --slide-id 256 --text 'Ask about the prototype.'
pptx get review.pptx --slide-id 256 --json
pptx audit review.pptx --json
```

Use `--help` on any command. The path is positional. Other arguments use kebab-case flags or a single `--args` JSON object with snake_case names. Booleans accept `--hidden` or `--hidden=false`. IDs identify objects across reordering. Indices, paragraph numbers and run numbers start at zero.

| Operation | Inputs and behavior |
| --- | --- |
| `info` | Slide size, counts, signature, protection and macro status |
| `outline` | Slide order, IDs, titles, hidden state and available layouts |
| `get` | Slide content, optionally filtered by `slide_id` |
| `audit` | Missing alternative text, unresolved tokens, empty slides, missing notes, off-slide shapes and low text contrast |
| `new` | Creates one blank slide with ID 256 at a new path |
| `edit` | Applies an ordered `edits` array to one presentation and saves once |
| `slide` | `add`, `duplicate`, `delete`, `reorder`, `hidden`, `background`, `layout`, `transition` |
| `shape` | `add`, `update`, `move`, `z-order`, `delete`, `group`, `ungroup`, `picture`, `connector` |
| `text` | `set` text on a shape, `replace` deck-wide or set a `hyperlink` by URL or target slide ID |
| `notes` | `set` or `clear` speaker notes |
| `chart` | `upsert` or `delete` a chart. Omit `shape_id` to create one |
| `fill` | Replace `{{key}}` tokens with an array of key/value pairs |

Colors use hex RGB. `xfrm` accepts `off_x`, `off_y`, `ext_cx`, `ext_cy` in EMUs (914400 per inch), `rot_60k` in 60000ths of a degree, and `flip_h` or `flip_v`. Use `layout_part` from `outline` to choose a layout.

```sh
pptx edit review.pptx --edits '[{"op":"slide","action":"add"},{"op":"notes","action":"set","slide_id":257,"text":"Forecast"}]'
pptx chart review.pptx --action upsert --slide-id 257 --kind line --series '[{"name":"Units","categories":["Q1","Q2"],"values":[12,18]}]'
```

Series edits patch the embedded workbook in memory. Use `x_values` for scatter charts. Omit `series` for title, style, grouping or kind changes to preserve workbook bytes. Chart data and presentation edits commit together.

## Files and output

- By default edits replace the input after checking its identity, timestamp, size and bytes. Supply `--output-path` for a new copy. Existing independent destinations are protected from overwrite.
- A signed presentation requires `--strip-signatures` and a distinct output file. Hard links to the source do not qualify. Converting a macro-enabled deck to `.pptx` requires `--allow-macro-loss` or `--strip-macros`.
- Deleting a slide with shapes, notes or comments requires `--confirm`. For batches, set `confirm` on the delete item or the batch. A failed batch leaves the original file untouched.
- `--root DIR` scopes presentation, output and picture paths. Relative paths start in DIR. Use `--read-only` to restrict access to the four read operations.
- `--max-output-chars` defaults to 32000. Pass a non-null `next_offset` back as `offset` for the next page of `get`. When one slide exceeds the budget, concatenate its `fragment` strings and parse the result as JSON. Pass both `offset` and `char_offset` from the corresponding next fields while `next_char_offset` is non-null.

## Servers

```sh
pptx mcp --root . --read-only
pptx serve --host 127.0.0.1 --port 0 --root .
```

The HTTP server prints the assigned address and session token to stderr. Send the token in the `Authorization` header using the Bearer scheme. All operations accept JSON via `POST /api/<operation>`. Reads also accept GET query parameters, for example `GET /api/get?path=review.pptx&slide_id=256`. Both MCP transports expose `pptx_<operation>` tools. Streamable HTTP uses `POST /mcp`.

## Development

Run `cargo test --locked --all-targets`. Set `PPTX_TEST_TIKTOKEN_PYTHON` to an interpreter with tiktoken for exact `o200k_base` catalog measurements. The integration suite also checks the Korean fixture, part-level undo and redo, chart data, scoped access and both transports.

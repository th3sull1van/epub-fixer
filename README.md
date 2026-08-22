# epub-fixer (Rust)

Rust port of the PowerShell tool: repairs EPUB files rejected by Google Play
Books with a "processing error".

## Build

```bash
cargo build --release
# binary at target/release/epub-fixer(.exe)
```

## Usage

```text
epub-fixer <file.epub | directory> [--out-dir DIR] [--language CODE]
```

Examples:

```bash
epub-fixer book.epub
epub-fixer ./books --language pt --out-dir ./fixed
```

Originals are never modified; output is `<name>-fixed.epub`.

## Repairs applied

Validated end-to-end on two real-world books that Google kept rejecting:

1. Adobe DRM watermark metas (`<meta name="Adept.resource" .../>`)
2. Empty TOC anchors `<a href="..."></a>`
3. Empty nested `<ol></ol>` blocks in the nav document
4. Invalid `role="presentation"` on anchors
5. Missing `remote-resources` property on SVG manifest items
6. Insecure `url(http://...)` font refs inside SVGs
7. Non-UUID `dc:identifier` unique-identifier (regenerated as UUID v4)
8. Optional: wrong `<dc:language>` (`--language pt`)

## Dependencies

- `zip` - EPUB container read/write (emits a spec-compliant STORED mimetype)
- `regex` - text repairs
- `uuid` - UUID v4 generation for the identifier repair
- `anyhow` - error handling

SHA-256 is implemented in-tree to keep the dependency tree small.

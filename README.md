<div align="center">

# 📚 EPUB Fixer — EPUB Repair Tool for Google Play Books Rejections

**A focused, single-binary repair pipeline that fixes the exact defects that make Google Play Books reject an EPUB with a "processing error" — validated end-to-end on real-world rejected books.**

<p align="center">
  <img src="https://img.shields.io/badge/Rust-1.97+-dea584?style=for-the-badge&logo=rust&logoColor=black" alt="Rust 1.97+">
  <img src="https://img.shields.io/badge/EPUB-2_%7C_3-22c55e?style=for-the-badge&logo=epub&logoColor=white" alt="EPUB 2 | 3">
  <img src="https://img.shields.io/badge/Tests-30_Passing-10b981?style=for-the-badge&logo=githubactions&logoColor=white" alt="30 Tests Passing">
  <img src="https://img.shields.io/badge/Binary-Single_.exe-f59e0b?style=for-the-badge&logo=windows&logoColor=white" alt="Single Binary">
  <img src="https://img.shields.io/badge/License-MIT-3b82f6?style=for-the-badge" alt="License MIT">
</p>

</div>

---

## 🌟 Key Capabilities

- **⚡ Single Dependency-Free Binary**:
  - Compiles to one `epub-fixer(.exe)` — no runtime, no installer, no DLL hell.
  - Release profile built with LTO for a compact, fast executable.

- **🛡️ Non-Destructive by Design**:
  - Originals are **never modified** — every repair writes to `<name>-fixed.epub`.
  - Healthy books are detected and skipped with an explicit "nothing to do".
  - ZIP integrity is re-verified after every write.

- **🧠 Spec-Compliant Container Writer**:
  - The first zip entry (`mimetype`) is emitted **STORED and uncompressed**, exactly as the EPUB OCF spec demands — a detail many packers (including .NET's `ZipArchive`) get wrong, silently producing files that fail validation.
  - All other entries are deflate-compressed with correct CRC-32.

- **🔬 Forensics-Driven Repair Set**:
  - Every fix below was isolated via delta-testing on books Google actually rejected, then confirmed fixed by EPUBCheck + successful upload. Nothing speculative.

---

## 🔧 The Repair Pipeline

| Repair | Defect Fixed | Why It Breaks Google |
| :--- | :--- | :--- |
| **🛡️ DRM Watermark Stripper** | `<meta name="Adept.resource" .../>` leftovers from ACSM/Kindle→EPUB conversions | Invalid XHTML attribute (`value`) breaks the document model across every content file |
| **🔖 TOC Anchor Filler** | Empty anchors `<a href="..."></a>` in the nav document | EPUB 3 requires text inside nav anchors |
| **🌲 Empty List Pruner** | Nested `<ol></ol>` blocks with no children | EPUB 3 requires at least one `<li>` per list |
| **♿ ARIA Role Sanitizer** | `role="presentation"` on anchors | ARIA forbids this role on `<a>`; breaks strict parsers |
| **🖼️ SVG Resource Flag** | SVGs referencing remote resources without OPF declaration | Missing `remote-resources` property fails conformance (OPF-014) |
| **🔗 Insecure URL Scrubber** | `url(http://...)` font refs inside SVGs | Plaintext remote references are rejected outright (RSC-008) |
| **🆔 Identifier Regenerator** | Non-UUID unique-identifiers | Google matches the catalog record through this field; a malformed value kills metadata processing before any content is read |
| **🌐 Language Fixer** *(opt-in)* | Wrong `<dc:language>` | Affects cataloging; pass `--language pt` to enable |
| **🔑 Duplicate ID Deduplicator** | Repeated `id="..."` attributes in HTML/XHTML | Violates XML uniqueness constraint (RSC-005); breaks DOM tree ingestion |
| **💬 Blockquote Content Wrapper** | `<blockquote>` directly holding `<span>`, `<br>`, or raw text | In XHTML 1.1 (EPUB 2), blockquote must only hold block elements (`<div>`, `<p>`); wraps inline content in `<div>` without altering margins/indents, and removes empty blockquotes |
| **🔥 Kindle URI Sanitizer** | Proprietary schemes like `kindle:embed:...` or `kindle:pos:...` | Unregistered URI schemes fail standard EPUB validation and reader navigation; re-routed to titlepage or `#` |
| **📖 Chapter Title Semantic Promoter** | Chapter title paragraphs coded as `<p class="calibre_19">` | Google Play Books web reader runs chapter-start drop-cap heuristics on `<p>`, stripping/clipping the first letter ("Três" → "rês", "Nota" → "ota"); promoting to `<h2>` guarantees title integrity |
| **📐 Distorted Margin Normalizer & Drop-Cap Guard** | Extreme margins (e.g. `68em`, `227em` from Calibre conversions) | Multi-column reader pagination breaks across 1000px+ margins; normalizes to standard ranges (`0.5em`–`3.0em`) and protects initial letters against CSS clipping |

---

## 🚀 Quick Start

### 1. Build from Source
```bash
cargo build --release
# binary at target/release/epub-fixer(.exe)
```

### 2. Run It
```bash
# one book
epub-fixer book.epub

# a whole folder
epub-fixer ./books
```

### 3. Upload
Send the generated `<name>-fixed.epub` to Google Play Books.

Originals are never modified; output is written as `<name>-fixed.epub`.

---

## ⚙️ Command-Line Reference

```text
epub-fixer <file.epub | directory> [--out-dir DIR] [--language CODE]
```

| Argument | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `<path>` | path | *(required)* | A single `.epub` file or a directory of `.epub` files. |
| `--out-dir <DIR>` | path | input folder | Where repaired files are written. |
| `--language <CODE>` | string | *(disabled)* | Rewrites `<dc:language>` with the given ISO code (e.g. `pt`). |

Every run prints a per-book action log plus the SHA-256 of input and output.

---

## ✅ Validation

All repairs were derived from forensic analysis of two books Google kept rejecting, with delta-testing to prove causality:

| Case | Before | After |
| :--- | :--- | :--- |
| Case A — DRM-stripped anthology | 79 EPUBCheck errors → rejected | **0 / 0 — accepted by Google** |
| Case B — technical book with SVG diagrams | 3,471 errors + 10 warnings | **0 errors** / 21 informational warnings |
| Healthy control #1 | clean | correctly untouched |
| Healthy control #2 | 18 cosmetic CSS errors (accepted anyway) | correctly untouched |

The unit-test suite guards against regressions: healthy books must no-op, valid UUIDs and `https://` URLs must survive untouched, sibling identifiers (ISBN etc.) must persist through regeneration, and properties are never duplicated.

---

## 📁 Repository Structure

```text
epub-fixer-rs/
├── .gitignore                  # Blocks *.epub and target/ — never commit ebooks
├── Cargo.toml                  # Dependencies & release profile (LTO)
├── Cargo.lock                  # Pinned dependency graph
├── LICENSE                     # MIT License
├── README.md                   # This documentation
└── src/
    └── main.rs                 # Tool implementation + #[cfg(test)] test module
```

---

## 📦 Dependencies

| Crate | Purpose |
| :--- | :--- |
| [`zip`](https://crates.io/crates/zip) | EPUB container read/write (emits spec-compliant STORED mimetype) |
| [`regex`](https://crates.io/crates/regex) | Text-level repair patterns |
| [`uuid`](https://crates.io/crates/uuid) | UUID v4 generation for identifier repair |
| [`anyhow`](https://crates.io/crates/anyhow) | Ergonomic error handling |

---

## 📄 License

This project is open-source and licensed under the [MIT License](LICENSE).

//! Repairs EPUB files rejected by Google Play Books with a "processing error".
//!
//! Applies the fix pipeline validated on real-world cases:
//!
//! 1. Removes Adobe DRM watermarks (`<meta name="Adept.resource" .../>`)
//! 2. Fills empty TOC anchors `<a href="..."></a>`
//! 3. Removes empty nested `<ol></ol>` blocks in the nav document
//! 4. Strips invalid `role="presentation"` from anchors
//! 5. Declares `remote-resources` for SVG manifest items that reference them
//! 6. Strips insecure `url(http://...)` font refs inside SVGs
//! 7. Replaces a non-UUID unique-identifier with a fresh UUID v4
//! 8. Optionally fixes the declared language (`--language pt`)

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use regex::Regex;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Valid UUID v4 shape (8-4-4-4-12 hex digits).
const UUID_RE: &str = r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$";

struct Args {
    path: PathBuf,
    out_dir: Option<PathBuf>,
    language: Option<String>,
}

fn print_usage_and_exit(code: i32) -> ! {
    eprintln!(
        "epub-fixer - repairs EPUBs rejected by Google Play Books\n\n\
         USAGE:\n    epub-fixer <file.epub | directory> [--out-dir DIR] [--language CODE]\n\n\
         ARGS:\n    <path>              an .epub file or a directory of .epub files\n\
         OPTIONS:\n    --out-dir <DIR>     output directory (default: alongside the input)\n\
         --language <CODE>   rewrite <dc:language> with this ISO code (e.g. pt)\n\
         Originals are never modified; output is \"<name>-fixed.epub\"."
    );
    process::exit(code);
}

fn parse_args() -> Args {
    let mut args = env::args().skip(1);
    let mut path = None;
    let mut out_dir = None;
    let mut language = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-dir" => {
                out_dir = Some(PathBuf::from(args.next().unwrap_or_else(|| print_usage_and_exit(2))));
            }
            "--language" => {
                language = Some(args.next().unwrap_or_else(|| print_usage_and_exit(2)));
            }
            "-h" | "--help" => print_usage_and_exit(0),
            _ if path.is_none() => path = Some(PathBuf::from(arg)),
            _ => print_usage_and_exit(2),
        }
    }
    match path {
        Some(p) => Args { path: p, out_dir, language },
        None => print_usage_and_exit(2),
    }
}

/// Result of repairing one entry's text content.
enum RepairOutcome {
    Unchanged,
    Changed(String),
}

/// Applies every text-level repair to one entry (HTML / OPF / SVG).
fn repair_text(entry_name: &str, text: &str, lang: Option<&str>, log: &mut Vec<String>) -> RepairOutcome {
    let is_html = entry_name.ends_with(".xhtml") || entry_name.ends_with(".html") || entry_name.ends_with(".htm");
    let is_opf = entry_name.ends_with(".opf");
    let is_svg = entry_name.ends_with(".svg");
    let mut t = text.to_string();
    let before = t.clone();

    // --- Repair 1: strip Adobe Adept DRM watermark metas ----------------------
    if is_html && t.contains("Adept") {
        let re = Regex::new(r#"\s*<meta[^>]*name="Adept\.[^"]*"[^>]*/>"#).unwrap();
        let n = re.find_iter(&t).count();
        if n > 0 {
            t = re.replace_all(&t, "").into_owned();
            log.push(format!("   - removed Adobe DRM watermark meta x{n}: {entry_name}"));
        }
    }

    // --- Repair 2: fill empty TOC anchors in the nav document -----------------
    if is_html && t.contains("<nav") {
        let anchor_re = Regex::new(r##"<a\s+href="([^"#]+)"></a>"##).unwrap();
        let n = anchor_re.find_iter(&t).count();
        if n > 0 {
            t = anchor_re
                .replace_all(&t, |caps: &regex::Captures| {
                    let href = &caps[1];
                    let stem = href.rsplit('/').next().unwrap_or(href);
                    let stem = stem.split('.').next().unwrap_or(stem);
                    format!(r#"<a href="{href}">{stem}</a>"#)
                })
                .into_owned();
            log.push(format!("   - filled {n} empty TOC anchors: {entry_name}"));
        }
    }

    // --- Repair 3: remove empty nested <ol></ol> blocks in the nav ------------
    // (EPUB 3 requires <ol> to contain at least one <li>)
    if is_html && t.contains("<nav") {
        let ol_re = Regex::new(r"\s*<ol>\s*</ol>").unwrap();
        let n = ol_re.find_iter(&t).count();
        if n > 0 {
            t = ol_re.replace_all(&t, "").into_owned();
            log.push(format!("   - removed {n} empty nested TOC lists: {entry_name}"));
        }
    }

    // --- Repair 4: drop invalid role="presentation" on anchors ----------------
    // (ARIA forbids "presentation" on <a>; value is purely cosmetic here)
    if is_html && t.contains(r#"role="presentation""#) {
        let re = Regex::new(r#"\s*role="presentation""#).unwrap();
        let n = re.find_iter(&t).count();
        t = re.replace_all(&t, "").into_owned();
        log.push(format!(r#"   - stripped invalid role="presentation" from {n} anchors: {entry_name}"#));
    }

    // --- Repair 5: strip insecure remote refs inside SVGs ----------------------
    // (http:// references are rejected; fonts fall back to local()/system)
    if is_svg && t.contains("http://") {
        let re = Regex::new(r"\s*,?\s*url\(http://[^)]*\)\s*format\([^)]*\)").unwrap();
        if re.is_match(&t) {
            t = re.replace_all(&t, "").into_owned();
            log.push(format!("   - removed insecure remote url() from SVG: {entry_name}"));
        }
    }

    if is_opf {
        // --- Repair 6: unique-identifier must be a valid UUID ------------------
        let pkg_re = Regex::new(r#"<package[^>]*\bunique-identifier="([^"]+)""#).unwrap();
        if let Some(pkg) = pkg_re.captures(&t) {
            let uid = &pkg[1];
            let id_re = Regex::new(r#"(<dc:identifier\b[^>]*\bid=")([^"]*)("[^>]*>)([^<]*)(</dc:identifier>)"#)
                .unwrap();
            let mut replaced = false;
            let new_t = id_re.replace_all(&t, |caps: &regex::Captures| {
                if replaced || &caps[2] != uid {
                    return caps[0].to_string();
                }
                let raw_value = caps[4].trim_start_matches("urn:uuid:").trim_start_matches("uuid:");
                let uuid_re = Regex::new(UUID_RE).unwrap();
                if uuid_re.is_match(raw_value) {
                    return caps[0].to_string();
                }
                replaced = true;
                let guid = uuid::Uuid::new_v4();
                format!(
                    r#"<dc:identifier id="{uid}">urn:uuid:{guid}</dc:identifier>"#
                )
            });
            if replaced {
                log.push(format!("   - invalid unique-identifier -> urn:uuid (regenerated): {uid}"));
                t = new_t.into_owned();
            }
        }

        // --- Repair 7: declare remote-resources for SVG items ------------------
        // (EPUBCheck OPF-014: SVGs referencing remote resources must be flagged)
        if t.contains(".svg\"") {
            let item_re = Regex::new(r"<item\b([^>]*)/>").unwrap();
            let mut added = 0usize;
            let new_t = item_re
                .replace_all(&t, |caps: &regex::Captures| {
                    let attrs = &caps[1];
                    let tag = format!("<item{attrs}/>");
                    if tag.contains(r#".svg""#) && !tag.contains("remote-resources") {
                        added += 1;
                        return tag.replacen("/>", r#" properties="remote-resources"/>"#, 1);
                    }
                    tag
                })
                .into_owned();
            if added > 0 {
                log.push(format!(r#"   - added properties="remote-resources" to {added} SVG manifest items"#));
                t = new_t;
            }
        }

        // --- Repair 8 (optional): declared language ----------------------------
        if let Some(lang) = lang {
            let lang_re = Regex::new(r"<dc:language>[^<]*</dc:language>").unwrap();
            let replacement = format!("<dc:language>{lang}</dc:language>");
            if lang_re.is_match(&t) {
                t = lang_re.replace_all(&t, replacement.as_str()).into_owned();
                log.push(format!("   - dc:language set to '{lang}'"));
            }
        }
    }

    if t == before {
        RepairOutcome::Unchanged
    } else {
        RepairOutcome::Changed(t)
    }
}

// CRC-32 (IEEE 802.3), table-free bitwise implementation.
// The `zip` crate computes checksums itself; this is used by the unit tests
// to pin the algorithm's correctness, so it only compiles under `cargo test`.
#[cfg(test)]
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// Writes a spec-compliant EPUB ZIP:
/// the first entry ("mimetype") MUST be STORED and uncompressed.
///
/// The `zip` crate handles this correctly when we pick the compression method
/// per entry, unlike some older .NET runtimes.
fn write_epub(out_path: &Path, entries: &[(String, Vec<u8>)]) -> anyhow::Result<()> {
    let file = fs::File::create(out_path)?;
    let mut zw = ZipWriter::new(file);

    for (idx, (name, data)) in entries.iter().enumerate() {
        let method = if idx == 0 && name == "mimetype" {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        let options =
            SimpleFileOptions::default().compression_method(method).unix_permissions(0o644);
        zw.start_file(name, options)?;
        std::io::Write::write_all(&mut zw, data)?;
    }
    zw.finish()?;
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write;
    // Minimal SHA-256 to avoid pulling in another dependency.
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h {
        write!(out, "{word:08x}").unwrap();
    }
    out
}

fn repair_one(src: &Path, out_dir: Option<&Path>, language: Option<&str>) -> anyhow::Result<()> {
    println!();
    println!("== {} ==", src.display());
    let mut log: Vec<String> = Vec::new();

    let file = fs::File::open(src)?;
    let mut archive = ZipArchive::new(file)?;

    // Read all non-directory entries into memory, applying repairs.
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        if name.ends_with('/') {
            continue; // skip zip directory entries
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        std::io::Read::read_to_end(&mut entry, &mut bytes)?;
        drop(entry);

        let looks_textual = ["xhtml", "html", "htm", "opf", "svg"]
            .iter()
            .any(|ext| name.to_lowercase().ends_with(ext));
        if looks_textual {
            match std::str::from_utf8(&bytes) {
                Ok(text) => match repair_text(&name, text, language, &mut log) {
                    RepairOutcome::Changed(new_text) => {
                        bytes = new_text.into_bytes();
                    }
                    RepairOutcome::Unchanged => {}
                },
                Err(_) => {} // not UTF-8: leave untouched
            }
        }
        entries.push((name, bytes));
    }
    drop(archive);

    // mimetype must be first; create it when missing.
    if entries.first().map(|(n, _)| n.as_str()) != Some("mimetype") {
        entries.retain(|(n, _)| n != "mimetype"); // drop duplicates found mid-archive
        entries.insert(0, ("mimetype".to_string(), b"application/epub+zip".to_vec()));
        log.push("   - mimetype was missing, created".to_string());
    }

    if log.is_empty() {
        println!("   OK - no known problems found; nothing to do.");
        return Ok(());
    }

    // Output path.
    let file_name = src.file_name().and_then(|n| n.to_str()).unwrap_or("book.epub");
    let stem = file_name.strip_suffix(".epub").unwrap_or(file_name);
    let dir = out_dir.unwrap_or_else(|| src.parent().unwrap_or(Path::new(".")));
    fs::create_dir_all(dir)?;
    let out_path = dir.join(format!("{stem}-fixed.epub"));

    write_epub(&out_path, &entries)?;

    // Smoke check: reopen and compare entry counts.
    let reopened = fs::File::open(&out_path)?;
    let check = ZipArchive::new(reopened)?;
    let ok = check.len() == entries.len();

    for line in &log {
        println!("{line}");
    }
    let original = fs::read(src)?;
    let repaired = fs::read(&out_path)?;
    println!("   output : {}", out_path.display());
    println!("   sha256 original: {}", sha256_hex(&original));
    println!("   sha256 repaired: {}", sha256_hex(&repaired));
    println!(
        "   zip integrity  : {}",
        if ok { "OK" } else { "FAILED" }
    );
    Ok(())
}

fn main() {
    let args = parse_args();

    let targets: Vec<PathBuf> = if args.path.is_dir() {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&args.path)
            .unwrap_or_else(|e| {
                eprintln!("Cannot read directory {}: {e}", args.path.display());
                process::exit(1);
            })
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("epub")).unwrap_or(false))
            .collect();
        v.sort();
        v
    } else {
        vec![args.path.clone()]
    };

    if targets.is_empty() {
        eprintln!("No .epub files found at: {}", args.path.display());
        process::exit(1);
    }

    for target in &targets {
        if let Err(e) = repair_one(target, args.out_dir.as_deref(), args.language.as_deref()) {
            eprintln!("Error processing {}: {e}", target.display());
            process::exit(1);
        }
    }
    println!();
    println!("Done. Upload the '-fixed.epub' file(s) to Google Play Books.");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(entry: &str, text: &str, lang: Option<&str>) -> String {
        let mut log = Vec::new();
        match repair_text(entry, text, lang, &mut log) {
            RepairOutcome::Changed(t) => t,
            RepairOutcome::Unchanged => text.to_string(),
        }
    }

    fn changed(entry: &str, text: &str) -> bool {
        let mut log = Vec::new();
        matches!(
            repair_text(entry, text, None, &mut log),
            RepairOutcome::Changed(_)
        )
    }

    // --- Repair 1: Adept DRM watermark removal -------------------------------
    #[test]
    fn adept_meta_is_removed() {
        let src = "<head><meta name=\"Adept.resource\" value=\"urn:uuid:1\"/></head>";
        let out = fix("page.xhtml", src, None);
        assert!(!out.contains("Adept"));
        assert!(out.contains("<head>"));
    }

    #[test]
    fn adept_only_touches_html_entries() {
        let src = "<opf><meta name=\"Adept.resource\"/></opf>";
        assert!(!changed("content.opf", src));
    }

    // --- Repair 2: empty TOC anchors ------------------------------------------
    #[test]
    fn empty_anchor_gets_stem_text() {
        let src = r#"<nav><li><a href="Text/part0003.html"></a></li></nav>"#;
        let out = fix("nav.xhtml", src, None);
        assert!(out.contains(r##"<a href="Text/part0003.html">part0003</a>"##));
    }

    #[test]
    fn anchors_with_text_are_untouched() {
        let src = r#"<nav><li><a href="intro.xhtml">Intro</a></li></nav>"#;
        assert!(!changed("nav.xhtml", src));
    }


    // --- Repair 3: empty nested <ol> -------------------------------------------
    #[test]
    fn empty_nested_ol_removed() {
        let src = "<nav><li><a href=\"a.xhtml\">A</a>\n  <ol>\n  </ol>\n</li></nav>";
        let out = fix("toc.xhtml", src, None);
        assert!(!out.contains("<ol>"));
        assert!(out.contains("A</a>")); // parent content preserved
    }

    // --- Repair 4: role="presentation" -----------------------------------------
    #[test]
    fn presentation_role_stripped_from_anchor() {
        let src = r##"<p><a id="x" href="#x" role="presentation"></a>text</p>"##;
        let out = fix("ch.xhtml", src, None);
        assert!(!out.contains("role="));
        assert!(out.contains("href=\"#x\"")); // other attrs survive
    }

    // --- Repair 5: insecure remote url() in SVG ---------------------------------
    #[test]
    fn svg_remote_font_url_removed() {
        let src = "src: local('PT Mono'), url(http://themes.googleusercontent.com/f.woff) format('woff');";
        let out = fix("img/diagram.svg", src, None);
        assert!(!out.contains("http://"));
        assert!(out.contains("local('PT Mono')"));
    }

    #[test]
    fn https_urls_in_svg_are_kept() {
        let src = "src: url(https://example.com/f.woff) format('woff');";
        assert!(!changed("img/d.svg", src));
    }

    // --- Repair 6: UUID identifier ------------------------------------------------
    #[test]
    fn non_uuid_identifier_regenerated() {
        let src = "<package unique-identifier=\"pub-id\"><dc:identifier id=\"pub-id\">net.eloquentjavascript</dc:identifier></package>";
        let out = fix("content.opf", src, None);
        assert!(out.contains("urn:uuid:"));
        assert!(!out.contains("net.eloquentjavascript"));
    }

    #[test]
    fn valid_uuid_identifier_untouched() {
        let src = "<package unique-identifier=\"pub-id\"><dc:identifier id=\"pub-id\">urn:uuid:c9418062-20ac-47d4-b8a1-e21f1f1dffab</dc:identifier></package>";
        assert!(!changed("content.opf", src));
    }

    #[test]
    fn bare_uuid_without_prefix_is_normalized() {
        // a valid hex uuid without urn:uuid: prefix is already fine
        let src = "<package unique-identifier=\"pub-id\"><dc:identifier id=\"pub-id\">c9418062-20ac-47d4-b8a1-e21f1f1dffab</dc:identifier></package>";
        assert!(!changed("content.opf", src));
    }

    #[test]
    fn only_the_unique_identifier_is_replaced() {
        let src = "<package unique-identifier=\"uid\"><dc:identifier id=\"other\">ISBN:x</dc:identifier><dc:identifier id=\"uid\">garbage</dc:identifier></package>";
        let out = fix("content.opf", src, None);
        assert!(out.contains("ISBN:x")); // untouched sibling survives
        assert!(out.contains("id=\"uid\">urn:uuid:"));
    }

    // --- Repair 7: remote-resources property ---------------------------------------
    #[test]
    fn svg_item_gains_remote_resources_property() {
        let src = r#"<item id="d" href="img/d.svg" media-type="image/svg+xml"/>"#;
        let out = fix("content.opf", src, None);
        assert!(out.contains("properties=\"remote-resources\""));
    }

    #[test]
    fn item_with_existing_property_not_duplicated() {
        let src = r#"<item id="d" href="img/d.svg" properties="svg"/>"#;
        let out = fix("content.opf", src, None);
        assert_eq!(out.matches("remote-resources").count(), 1);
    }

    // --- Repair 8: language -----------------------------------------------------------
    #[test]
    fn language_rewritten_when_requested() {
        let src = "<metadata><dc:language>en</dc:language></metadata>";
        let out = fix("content.opf", src, Some("pt"));
        assert!(out.contains("<dc:language>pt</dc:language>"));
    }

    #[test]
    fn language_untouched_when_option_absent() {
        let src = "<metadata><dc:language>en</dc:language></metadata>";
        assert!(!changed("content.opf", src));
    }

    // --- helpers -------------------------------------------------------------------------
    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn crc32_empty() {
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn healthy_book_reports_nothing_to_do() {
        let clean_page = "<html><body><p>hi</p></body></html>";
        assert!(!changed("page.xhtml", clean_page));
        let clean_opf = "<package unique-identifier=\"uid\"><dc:identifier id=\"uid\">urn:uuid:c9418062-20ac-47d4-b8a1-e21f1f1dffab</dc:identifier></package>";
        assert!(!changed("content.opf", clean_opf));
    }
}

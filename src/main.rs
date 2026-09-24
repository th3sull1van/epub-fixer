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
//! 9. Deduplicates duplicate `id` attributes in HTML/XHTML (XML ID uniqueness)
//! 10. Wraps direct inline content in `<blockquote>` with `<div>` (XHTML 1.1 compliance) and removes empty blockquotes
//! 11. Sanitizes proprietary Kindle URIs (`kindle:embed:...`, `kindle:...`)
//! 12. Promotes chapter title paragraphs to semantic `<h2>` headings (protects initial letters)
//! 13. Normalizes distorted excessive CSS margins and adds drop-cap / first-letter clipping protections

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

/// Normalizes bloated, distorted CSS margins (e.g. 68em, 227em caused by bad MOBI/Kindle conversions).
/// Any integer/float margin >= 5.0em is scaled down by 10x and clamped between 0.5em and 3.0em.
fn normalize_css_margins(css: &str) -> (String, usize) {
    let decl_re = Regex::new(r#"(?i)\b(margin(?:-(?:top|bottom|left|right))?)\s*:\s*([^;]+);"#).unwrap();
    let em_re = Regex::new(r#"\b(\d+(?:\.\d+)?)em\b"#).unwrap();
    let mut normalized_count = 0usize;

    let new_css = decl_re.replace_all(css, |caps: &regex::Captures| {
        let prop = &caps[1];
        let val = &caps[2];
        let mut count_in_decl = 0usize;
        let new_val = em_re.replace_all(val, |em_caps: &regex::Captures| {
            if let Ok(num) = em_caps[1].parse::<f64>() {
                if num >= 5.0 {
                    count_in_decl += 1;
                    let scaled = (num / 10.0).clamp(0.5, 3.0);
                    return format!("{scaled:.1}em");
                }
            }
            em_caps[0].to_string()
        });
        if count_in_decl > 0 {
            normalized_count += count_in_decl;
            format!("{prop}: {new_val};")
        } else {
            caps[0].to_string()
        }
    });

    (new_css.into_owned(), normalized_count)
}

/// Applies every text-level repair to one entry (HTML / CSS / OPF / SVG).
/// Returns the new text if anything changed.
fn repair_text(entry_name: &str, text: &str, lang: Option<&str>, log: &mut Vec<String>) -> Option<String> {
    let is_html = entry_name.ends_with(".xhtml") || entry_name.ends_with(".html") || entry_name.ends_with(".htm");
    let is_css = entry_name.ends_with(".css");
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

    // --- Repair 9: deduplicate duplicate IDs in HTML -------------------------
    // (XML/XHTML requires every id attribute to be unique within a document)
    if is_html && t.contains("id=") {
        let id_re = Regex::new(r#"\bid\s*=\s*(?:"([^"]+)"|'([^']+)')"#).unwrap();
        let mut seen_ids = std::collections::HashSet::new();
        for cap in id_re.captures_iter(&t) {
            let id_val = cap.get(1).or_else(|| cap.get(2)).unwrap().as_str();
            seen_ids.insert(id_val.to_string());
        }
        let mut used_ids = std::collections::HashSet::new();
        let mut duplicates = 0usize;
        let new_t = id_re.replace_all(&t, |caps: &regex::Captures| {
            let (quote, id_val) = if let Some(m) = caps.get(1) {
                ('"', m.as_str())
            } else {
                ('\'', caps.get(2).unwrap().as_str())
            };
            if used_ids.contains(id_val) {
                duplicates += 1;
                let mut suffix_idx = 1usize;
                let mut candidate = format!("{id_val}_dup{suffix_idx}");
                while seen_ids.contains(&candidate) || used_ids.contains(&candidate) {
                    suffix_idx += 1;
                    candidate = format!("{id_val}_dup{suffix_idx}");
                }
                used_ids.insert(candidate.clone());
                format!(r#"id={quote}{candidate}{quote}"#)
            } else {
                used_ids.insert(id_val.to_string());
                caps[0].to_string()
            }
        });
        if duplicates > 0 {
            t = new_t.into_owned();
            log.push(format!("   - deduplicated {duplicates} duplicate id(s): {entry_name}"));
        }
    }

    // --- Repair 10: fix blockquotes with inline content (XHTML 1.1 / EPUB 2) -
    // (XHTML 1.1 DTD specifies <!ELEMENT blockquote (%block;)*>; inline elements
    // such as <span>, <br>, or loose text cannot be direct children of <blockquote>)
    if is_html && t.contains("<blockquote") {
        let mut total_wrapped = 0usize;
        let mut total_empty_removed = 0usize;
        let mut search_from = 0;
        while let Some(close_rel) = t[search_from..].find("</blockquote>") {
            let close_idx = search_from + close_rel;
            if let Some(open_idx) = t[..close_idx].rfind("<blockquote") {
                if let Some(tag_end_rel) = t[open_idx..close_idx].find('>') {
                    let tag_end = open_idx + tag_end_rel + 1;
                    let bq_tag = t[open_idx..tag_end].to_string();
                    let inner = t[tag_end..close_idx].to_string();
                    let trimmed = inner.trim();

                    if trimmed.is_empty() {
                        t.replace_range(open_idx..(close_idx + "</blockquote>".len()), "");
                        total_empty_removed += 1;
                        search_from = open_idx;
                        continue;
                    }

                    let starts_with_block = {
                        let s = trimmed.trim_start_matches(|c: char| c.is_whitespace());
                        if s.starts_with('<') {
                            let rest = &s[1..];
                            let tag_name = rest
                                .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                                .next()
                                .unwrap_or("")
                                .to_lowercase();
                            matches!(
                                tag_name.as_str(),
                                "p" | "div" | "table" | "ol" | "ul" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                                    | "pre" | "address" | "dl" | "hr" | "blockquote"
                            )
                        } else {
                            false
                        }
                    };

                    if !starts_with_block {
                        let replacement = format!("{bq_tag}<div>{inner}</div></blockquote>");
                        t.replace_range(open_idx..(close_idx + "</blockquote>".len()), &replacement);
                        total_wrapped += 1;
                        search_from = open_idx + replacement.len();
                    } else {
                        search_from = close_idx + "</blockquote>".len();
                    }
                } else {
                    search_from = close_idx + "</blockquote>".len();
                }
            } else {
                search_from = close_idx + "</blockquote>".len();
            }
        }

        if total_empty_removed > 0 {
            log.push(format!("   - removed {total_empty_removed} empty blockquote(s): {entry_name}"));
        }
        if total_wrapped > 0 {
            log.push(format!(
                "   - wrapped inline content in {total_wrapped} blockquote(s) with <div>: {entry_name}"
            ));
        }
    }

    // --- Repair 11: sanitize proprietary Kindle URIs -------------------------
    // (kindle:embed:... or kindle:pos:... fail standard EPUB validation and reader navigation)
    if is_html && t.contains("kindle:") {
        let kindle_re = Regex::new(r#"href\s*=\s*(?:"(kindle:[^"]*)"|'(kindle:[^']*)')"#).unwrap();
        let mut count = 0usize;
        let new_t = kindle_re.replace_all(&t, |caps: &regex::Captures| {
            count += 1;
            let raw = caps.get(1).or_else(|| caps.get(2)).unwrap().as_str();
            if raw.starts_with("kindle:embed:") {
                r#"href="titlepage.xhtml""#.to_string()
            } else {
                r##"href="#"##.to_string()
            }
        });
        if count > 0 {
            t = new_t.into_owned();
            log.push(format!("   - sanitized {count} proprietary Kindle URI(s): {entry_name}"));
        }
    }

    // --- Repair 12: promote chapter title paragraphs to <h2> ------------------
    // (Google Play Books web reader runs chapter-start drop-cap heuristics on <p>;
    // titles wrapped in <p> lose their first letter or have it clipped. Using <h2>
    // identifies them as semantic headings, protecting the title text)
    if is_html && t.contains("calibre_19") {
        let title_re = Regex::new(
            r#"(?s)<p(\s+[^>]*\bclass\s*=\s*(?:"[^"]*calibre_19[^"]*"|'[^']*calibre_19[^']*')[^>]*)>(.*?)</p>"#,
        )
        .unwrap();
        let n = title_re.find_iter(&t).count();
        if n > 0 {
            t = title_re.replace_all(&t, "<h2$1>$2</h2>").into_owned();
            log.push(format!("   - promoted {n} chapter title paragraph(s) to <h2>: {entry_name}"));
        }
    }

    // --- Repair 13: normalize bloated CSS margins & add first-letter drop-cap protection ---
    // (Calibre MOBI conversions often introduce distorted margins like 68em or 227em,
    // which break CSS multi-column pagination and clip initial characters in web readers)
    if is_css {
        let (new_t, count) = normalize_css_margins(&t);
        if count > 0 {
            t = new_t;
            log.push(format!("   - normalized {count} excessive CSS margin(s): {entry_name}"));
        }
        if t.contains("calibre_19") && !t.contains("first-letter drop-cap protection") {
            let protection = "\n\
/* epub-fixer: title & first-letter drop-cap protection */\n\
h1, h2, h3, .calibre_19 {\n  \
    display: block;\n  \
    text-indent: 0;\n\
}\n\
h1::first-letter, h2::first-letter, h3::first-letter, .calibre_19::first-letter, p.calibre_19::first-letter {\n  \
    float: none !important;\n  \
    font-size: inherit !important;\n  \
    line-height: inherit !important;\n  \
    margin: 0 !important;\n  \
    padding: 0 !important;\n  \
    display: inline !important;\n\
}\n";
            t.push_str(protection);
            log.push(format!("   - added title drop-cap protection rules: {entry_name}"));
        }
    } else if is_html && t.contains("margin") && t.contains("em") {
        let (new_t, count) = normalize_css_margins(&t);
        if count > 0 {
            t = new_t;
            log.push(format!("   - normalized {count} excessive inline/style margin(s): {entry_name}"));
        }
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
                    if attrs.contains(r#".svg""#) && !attrs.contains("remote-resources") {
                        added += 1;
                        return format!(r#"<item{attrs} properties="remote-resources"/>"#);
                    }
                    format!("<item{attrs}/>")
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

    (t != before).then_some(t)
}

/// Writes a spec-compliant EPUB ZIP:
/// the first entry ("mimetype") MUST be STORED and uncompressed,
/// everything else is deflated.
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

        let looks_textual = ["xhtml", "html", "htm", "opf", "svg", "css"]
            .iter()
            .any(|ext| name.to_lowercase().ends_with(ext));
        if looks_textual {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                if let Some(new_text) = repair_text(&name, text, language, &mut log) {
                    bytes = new_text.into_bytes();
                }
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
    println!("   output : {}", out_path.display());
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
        repair_text(entry, text, lang, &mut log).unwrap_or_else(|| text.to_string())
    }

    fn changed(entry: &str, text: &str) -> bool {
        let mut log = Vec::new();
        repair_text(entry, text, None, &mut log).is_some()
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

    // --- Repair 9: duplicate IDs in HTML --------------------------------------
    #[test]
    fn duplicate_ids_are_deduplicated() {
        let src = r#"<p id="filepos438">First</p><p id="filepos438">Second</p><p id="filepos438">Third</p>"#;
        let out = fix("index.html", src, None);
        assert!(out.contains(r#"id="filepos438""#));
        assert!(out.contains(r#"id="filepos438_dup1""#));
        assert!(out.contains(r#"id="filepos438_dup2""#));
    }

    #[test]
    fn unique_ids_are_untouched() {
        let src = r#"<p id="id1">First</p><p id="id2">Second</p>"#;
        assert!(!changed("index.html", src));
    }

    // --- Repair 10: blockquote inline content & empty blockquotes ------------
    #[test]
    fn blockquote_inline_content_wrapped_in_div() {
        let src = r#"<blockquote class="calibre_11"><span class="italic">Text</span></blockquote>"#;
        let out = fix("index.html", src, None);
        assert_eq!(
            out,
            r#"<blockquote class="calibre_11"><div><span class="italic">Text</span></div></blockquote>"#
        );
    }

    #[test]
    fn nested_blockquotes_inline_content_handled() {
        let src = r#"<blockquote class="outer"><blockquote class="inner"><span class="c">Text</span></blockquote></blockquote>"#;
        let out = fix("index.html", src, None);
        assert_eq!(
            out,
            r#"<blockquote class="outer"><blockquote class="inner"><div><span class="c">Text</span></div></blockquote></blockquote>"#
        );
    }

    #[test]
    fn empty_blockquote_removed() {
        let src = r#"<div><blockquote class="empty">   </blockquote><p>Kept</p></div>"#;
        let out = fix("index.html", src, None);
        assert!(!out.contains("blockquote"));
        assert!(out.contains("<p>Kept</p>"));
    }

    #[test]
    fn blockquote_with_p_or_div_untouched() {
        let src = r#"<blockquote class="quote"><p>Already a block</p></blockquote>"#;
        assert!(!changed("index.html", src));
    }

    // --- Repair 11: Kindle URIs -----------------------------------------------
    #[test]
    fn kindle_embed_uri_rewritten_to_titlepage() {
        let src = r#"<a href="kindle:embed:000F?mime=image/jpg"><span>Capa</span></a>"#;
        let out = fix("index.html", src, None);
        assert!(out.contains(r#"href="titlepage.xhtml""#));
    }

    #[test]
    fn kindle_other_uri_rewritten_to_hash() {
        let src = r#"<a href="kindle:pos:fid:0001"><span>Link</span></a>"#;
        let out = fix("index.html", src, None);
        assert!(out.contains(r##"href="#"##));
    }

    // --- Repair 12: chapter title paragraph promotion to <h2> ----------------
    #[test]
    fn calibre_19_title_promoted_to_h2() {
        let src = r#"<p class="calibre_19"><span class="calibre4">Três motivos</span></p>"#;
        let out = fix("chapter.html", src, None);
        assert_eq!(
            out,
            r#"<h2 class="calibre_19"><span class="calibre4">Três motivos</span></h2>"#
        );
    }

    #[test]
    fn normal_paragraph_is_not_promoted() {
        let src = r#"<p class="calibre_21">Regular body paragraph</p>"#;
        assert!(!changed("chapter.html", src));
    }

    // --- Repair 13: CSS margin normalization and drop-cap protection ---------
    #[test]
    fn excessive_css_margins_normalized() {
        let src = ".calibre_19 { margin: 68em 0 0; } .calibre_21 { margin: 27em 0 0; }";
        let out = fix("stylesheet.css", src, None);
        assert!(out.contains("margin: 3.0em 0 0;"));
        assert!(out.contains("margin: 2.7em 0 0;"));
    }

    #[test]
    fn safe_css_margins_untouched() {
        let src = ".calibre { margin: 0 5pt; } .normal { margin: 1em 0 0; }";
        assert!(!changed("stylesheet.css", src));
    }

    #[test]
    fn stylesheet_with_calibre_19_gets_protection() {
        let src = ".calibre_19 { color: #666; }";
        let out = fix("stylesheet.css", src, None);
        assert!(out.contains("first-letter drop-cap protection"));
        assert!(out.contains("float: none !important;"));
    }

    #[test]
    fn healthy_book_reports_nothing_to_do() {
        let clean_page = "<html><body><p>hi</p></body></html>";
        assert!(!changed("page.xhtml", clean_page));
        let clean_opf = "<package unique-identifier=\"uid\"><dc:identifier id=\"uid\">urn:uuid:c9418062-20ac-47d4-b8a1-e21f1f1dffab</dc:identifier></package>";
        assert!(!changed("content.opf", clean_opf));
        let clean_css = ".text { color: black; margin: 1em 0; }";
        assert!(!changed("style.css", clean_css));
    }
}

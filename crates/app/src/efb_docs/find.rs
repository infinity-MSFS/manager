// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Search in a document's text.
//!
//! The whole text is read once per document and kept (over a thousand pages
//! take about a second), so a search after the first is a scan of memory and
//! can answer while the query is typed. Where a match sits on its page is
//! only worked out for the page on show.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use infinity_efb_server::{DocBox, DocHit, DocHits, ProviderError};
use pdfium_render::prelude::*;
use tokio::sync::Mutex;

use super::{bind, blocking, fractions, render_config, render_error, render_size};

/// Matches per answer, which goes to every client. The client asks on from
/// there for more.
const HITS_PER_ANSWER: usize = 100;
const MAX_MARKS: usize = 1000;
const MAX_QUERY: usize = 200;
/// Characters of the text shown before and after a match.
const BEFORE: usize = 40;
const AFTER: usize = 80;

/// The text of the document last searched.
#[derive(Default)]
pub(super) struct Texts {
    last: Mutex<Option<DocText>>,
}

struct DocText {
    pdf: PathBuf,
    modified: Option<SystemTime>,
    pages: Arc<Vec<PageText>>,
}

struct PageText {
    original: String,
    folded: String,
}

impl Texts {
    pub(super) async fn search(
        &self,
        pdf: PathBuf,
        query: &str,
        from: usize,
        lib_dir: Option<PathBuf>,
    ) -> Result<DocHits, ProviderError> {
        let pages = self.pages(pdf, lib_dir).await?;
        let needle = needle(query);
        blocking(move || Ok(hits(&pages, &needle, from))).await
    }

    /// Held while the text is read, so a second search waits for it rather
    /// than reading it again.
    async fn pages(
        &self,
        pdf: PathBuf,
        lib_dir: Option<PathBuf>,
    ) -> Result<Arc<Vec<PageText>>, ProviderError> {
        let modified = std::fs::metadata(&pdf).and_then(|m| m.modified()).ok();
        let mut last = self.last.lock().await;
        if let Some(text) = last.as_ref()
            && text.pdf == pdf
            && text.modified == modified
        {
            return Ok(text.pages.clone());
        }
        let source = pdf.clone();
        let pages = Arc::new(blocking(move || read(&source, lib_dir.as_deref())).await?);
        *last = Some(DocText {
            pdf,
            modified,
            pages: pages.clone(),
        });
        Ok(pages)
    }
}

fn read(pdf: &Path, lib_dir: Option<&Path>) -> Result<Vec<PageText>, ProviderError> {
    let pdfium = bind(lib_dir)?;
    let doc = pdfium.load_pdf_from_file(pdf, None).map_err(render_error)?;
    Ok(doc
        .pages()
        .iter()
        .map(|page| {
            // Not `PdfPageText::all`, which clips to the page as it lies
            // before it is turned and so loses text on a turned one.
            let original: String = page
                .text()
                .map(|t| t.chars().iter().filter_map(|c| c.unicode_char()).collect())
                .unwrap_or_default();
            let folded = Folded::new(original.chars()).text;
            PageText { original, folded }
        })
        .collect())
}

/// Text as it is compared: lower case, any run of white space (a line's end
/// too) as one space, a word hyphenated over two lines whole again, and the
/// dashes and quotes a keyboard does not have as the ones it does.
struct Folded {
    text: String,
    /// For each byte of `text`, the character of the original it came from.
    at: Vec<usize>,
}

impl Folded {
    fn new(original: impl Iterator<Item = char>) -> Self {
        let mut out = Self {
            text: String::new(),
            at: Vec::new(),
        };
        let mut joining = false;
        for (i, c) in original.enumerate() {
            match c {
                // PDFium's own mark for a hyphen at a line's end, and the
                // soft hyphen.
                '\u{2}' | '\u{ad}' => joining = true,
                c if c.is_whitespace() => {
                    if !joining && !out.text.ends_with(' ') {
                        out.push(' ', i);
                    }
                }
                c if c.is_control() => {}
                c => {
                    joining = false;
                    for c in plain(c).to_lowercase() {
                        out.push(c, i);
                    }
                }
            }
        }
        out
    }

    fn push(&mut self, c: char, from: usize) {
        self.text.push(c);
        self.at.resize(self.text.len(), from);
    }

    /// The original's characters under each match, first and last.
    fn matches(&self, needle: &str) -> impl Iterator<Item = (usize, usize)> {
        self.text.match_indices(needle).filter_map(|(b, m)| {
            let first = *self.at.get(b)?;
            let last = *self.at.get(b + m.len() - 1)?;
            Some((first, last))
        })
    }
}

fn plain(c: char) -> char {
    match c {
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
        '\u{201c}' | '\u{201d}' | '\u{2033}' => '"',
        c => c,
    }
}

fn needle(query: &str) -> String {
    Folded::new(query.chars().take(MAX_QUERY))
        .text
        .trim()
        .to_owned()
}

fn hits(pages: &[PageText], needle: &str, from: usize) -> DocHits {
    let mut out = DocHits {
        searchable: pages.iter().any(|p| !p.folded.trim().is_empty()),
        ..DocHits::default()
    };
    if needle.is_empty() {
        return out;
    }
    for (i, page) in pages.iter().enumerate() {
        let here = page.folded.matches(needle).count();
        let first = out.total;
        out.total += here;
        if here == 0 || out.total <= from || out.hits.len() >= HITS_PER_ANSWER {
            continue;
        }
        let chars: Vec<char> = page.original.chars().collect();
        let folded = Folded::new(chars.iter().copied());
        out.hits.extend(
            folded
                .matches(needle)
                .enumerate()
                .skip(from.saturating_sub(first))
                .take(HITS_PER_ANSWER - out.hits.len())
                .map(|(nth, (a, b))| hit(i + 1, nth, &chars, a, b)),
        );
    }
    out
}

fn hit(page: usize, nth: usize, chars: &[char], first: usize, last: usize) -> DocHit {
    let slice = |a: usize, b: usize| one_line(chars.get(a..b).unwrap_or_default());
    let start = first.saturating_sub(BEFORE);
    let end = (last + 1 + AFTER).min(chars.len());
    let mut before = slice(start, first);
    let mut after = slice(last + 1, end);
    // Not part of a word, unless the page starts or ends there.
    if start > 0
        && let Some(space) = before.find(' ')
    {
        before = format!("...{}", &before[space..]);
    }
    if end < chars.len()
        && let Some(space) = after.rfind(' ')
    {
        after = format!("{} ...", &after[..space]);
    }
    DocHit {
        page,
        nth,
        before,
        text: slice(first, last + 1),
        after,
    }
}

fn one_line(chars: &[char]) -> String {
    let mut out = String::new();
    for &c in chars {
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Where the matches are on one page, in the order `hits` numbers them: a box
/// for each line a match is on.
pub(super) fn marks(
    pdf: &Path,
    index: usize,
    query: &str,
    lib_dir: Option<&Path>,
) -> Result<Vec<Vec<DocBox>>, ProviderError> {
    let needle = needle(query);
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let pdfium = bind(lib_dir)?;
    let doc = pdfium.load_pdf_from_file(pdf, None).map_err(render_error)?;
    let index = u16::try_from(index).map_err(render_error)?;
    let page = doc.pages().get(index).map_err(render_error)?;
    let text = page.text().map_err(render_error)?;
    let chars = text.chars();
    let chars: Vec<_> = chars
        .iter()
        .filter_map(|c| Some((c.unicode_char()?, c)))
        .collect();
    let config = render_config();
    let (width, height) = render_size(&page);
    let place = |c: &PdfPageTextChar<'_>| {
        let r = c.loose_bounds().ok()?;
        let a = page.points_to_pixels(r.left(), r.top(), &config).ok()?;
        let b = page.points_to_pixels(r.right(), r.bottom(), &config).ok()?;
        let (x1, x2) = fractions(a.0, b.0, width);
        let (y1, y2) = fractions(a.1, b.1, height);
        (x2 > x1 && y2 > y1).then_some([x1, y1, x2, y2])
    };
    Ok(Folded::new(chars.iter().map(|(c, _)| *c))
        .matches(&needle)
        .take(MAX_MARKS)
        .map(|(first, last)| {
            let on = chars.get(first..=last).unwrap_or_default();
            lines(
                on.iter()
                    .filter(|(c, _)| !c.is_whitespace())
                    .filter_map(|(_, c)| place(c)),
            )
        })
        .collect())
}

/// `[left, top, right, bottom]` boxes in reading order, those level with one
/// another made one.
fn lines(boxes: impl Iterator<Item = [f32; 4]>) -> Vec<DocBox> {
    let mut out: Vec<[f32; 4]> = Vec::new();
    for b in boxes {
        match out.last_mut() {
            Some(l) if l[3].min(b[3]) - l[1].max(b[1]) > 0.5 * (l[3] - l[1]).min(b[3] - b[1]) => {
                *l = [
                    l[0].min(b[0]),
                    l[1].min(b[1]),
                    l[2].max(b[2]),
                    l[3].max(b[3]),
                ];
            }
            _ => out.push(b),
        }
    }
    out.into_iter()
        .map(|[x1, y1, x2, y2]| DocBox {
            x: x1,
            y: y1,
            w: x2 - x1,
            h: y2 - y1,
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn pages(texts: &[&str]) -> Vec<PageText> {
        texts
            .iter()
            .map(|t| PageText {
                original: (*t).to_owned(),
                folded: Folded::new(t.chars()).text,
            })
            .collect()
    }

    fn found(text: &str, query: &str) -> usize {
        hits(&pages(&[text]), &needle(query), 0).total
    }

    #[test]
    fn text_is_compared_as_a_reader_would() {
        assert_eq!(
            found("Hydraulic PUMP and hydraulic pump", "hydraulic pump"),
            2
        );
        assert_eq!(
            found("the stall\r\nmargin, the stall  margin", " Stall   margin "),
            2
        );
        assert_eq!(found("hydrau\u{2}\r\nlic", "hydraulic"), 1);
        assert_eq!(
            found(
                "\u{2212}40 \u{b0}C, the crew\u{2019}s \u{201c}OFF\u{201d}",
                "-40"
            ),
            1
        );
        assert_eq!(
            found("the crew\u{2019}s \u{201c}OFF\u{201d}", "crew's \"off\""),
            1
        );
        assert_eq!(found("flaps", "slats"), 0);
        assert_eq!(found("flaps", "   "), 0);
    }

    #[test]
    fn a_hit_shows_the_words_round_it() {
        let text = format!(
            "{} the first\r\nengine \u{130}s started after it {}",
            "word ".repeat(30),
            "word ".repeat(30)
        );
        let all = hits(&pages(&["nothing", &text]), &needle("ENGINE"), 0);
        let hit = all.hits.first().unwrap();
        assert_eq!((all.total, hit.page, hit.nth), (1, 2, 0));
        assert_eq!(hit.text, "engine");
        assert!(hit.before.starts_with("... word"), "{}", hit.before);
        assert!(hit.before.ends_with("the first "), "{}", hit.before);
        assert!(hit.after.starts_with(" \u{130}s started"), "{}", hit.after);
        assert!(hit.after.ends_with("word ..."), "{}", hit.after);

        let whole = hits(&pages(&["An engine fire"]), &needle("engine"), 0);
        let hit = whole.hits.first().unwrap();
        assert_eq!((hit.before.as_str(), hit.after.as_str()), ("An ", " fire"));
    }

    #[test]
    fn hits_are_given_in_batches() {
        let page = "fuel ".repeat(70);
        let pages = pages(&[&page, "no match", &page, &page]);
        let at = |from| {
            let h = hits(&pages, "fuel", from);
            assert_eq!(h.total, 210);
            h.hits.iter().map(|h| (h.page, h.nth)).collect::<Vec<_>>()
        };
        let (a, b, c) = (at(0), at(100), at(200));
        assert_eq!((a.len(), b.len(), c.len()), (100, 100, 10));
        assert_eq!((a[99], b[0]), ((3, 29), (3, 30)));
        assert_eq!((b[99], c[0], c[9]), ((4, 59), (4, 60), (4, 69)));
        assert!(at(210).is_empty());
    }

    /// Two pages of 600 x 800 with the same three lines, the second turned a
    /// quarter.
    fn sample() -> Vec<u8> {
        let text = "BT /F1 20 Tf 60 700 Td (The Hydraulic Pump, then) Tj \
                    0 -40 Td (another hydraulic) Tj 0 -40 Td (pump) Tj ET";
        let stream = format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len());
        let font = "/Resources << /Font << /F1 << /Type /Font /Subtype /Type1 \
                    /BaseFont /Courier >> >> >> /Contents 5 0 R";
        crate::efb_docs::tests::pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 600 800] >>",
            &format!("<< /Type /Page /Parent 2 0 R {font} >>"),
            &format!("<< /Type /Page /Parent 2 0 R /Rotate 90 {font} >>"),
            &stream,
        ])
    }

    #[tokio::test]
    #[ignore = "needs the PDFium library in apps/desktop/resources"]
    async fn a_document_is_searched() {
        let dir = std::env::temp_dir().join(format!("infinity-efb-find-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.pdf");
        std::fs::write(&file, sample()).unwrap();
        let lib = Some(crate::efb_docs::tests::resources());

        let texts = Texts::default();
        let found = async |query| {
            let found = texts
                .search(file.clone(), query, 0, lib.clone())
                .await
                .unwrap();
            assert!(found.searchable && found.total == found.hits.len());
            let at = found.hits.iter().map(|h| (h.page, h.nth));
            at.collect::<Vec<_>>()
        };
        // The turned page's lines run down the image and are read from its
        // left edge, the last line first.
        assert_eq!(found("hydraulic pump").await, [(1, 0), (1, 1), (2, 0)]);
        assert_eq!(found("pump another").await, [(2, 0)]);

        let on = marks(&file, 0, "hydraulic pump", lib.as_deref()).unwrap();
        let lines: Vec<_> = on.iter().map(Vec::len).collect();
        assert_eq!(lines, [1, 2], "the second runs over a line's end");
        // Courier is 0.6 em wide: 12 pt a letter, "The " before the first.
        let first = on[0][0];
        assert!((first.x - 108.0 / 600.0).abs() < 0.005, "{first:?}");
        assert!((first.w - 14.0 * 12.0 / 600.0).abs() < 0.01, "{first:?}");
        // Its baseline is 100 pt down the page, its letters above it.
        assert!(first.y < 0.125 && first.y > 0.095, "{first:?}");
        assert!(first.y + first.h > 0.125 && first.h < 0.04, "{first:?}");

        // Turned clockwise, a line runs down the image and the top of the
        // page is its right edge.
        let turned = marks(&file, 1, "the hydraulic", lib.as_deref()).unwrap();
        let all = turned[0]
            .iter()
            .fold((1.0f32, 0.0f32), |(a, b), m| (a.min(m.y), b.max(m.y + m.h)));
        assert!(turned[0].iter().all(|m| m.x > 0.86 && m.x + m.w < 0.91));
        assert!(
            (all.0 - 0.1).abs() < 0.01 && (all.1 - 0.36).abs() < 0.01,
            "{all:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scan_is_not_searchable() {
        assert!(!hits(&pages(&["", " \r\n"]), "fuel", 0).searchable);
        assert!(hits(&pages(&["", "x"]), "fuel", 0).searchable);
    }

    #[test]
    fn a_match_over_two_lines_has_two_boxes() {
        let boxes = lines(
            [
                [0.8, 0.1, 0.85, 0.12],
                [0.85, 0.098, 0.9, 0.12],
                [0.1, 0.13, 0.15, 0.15],
            ]
            .into_iter(),
        );
        assert_eq!(boxes.len(), 2);
        assert!((boxes[0].w - 0.1).abs() < 1e-5 && (boxes[0].y - 0.098).abs() < 1e-5);
    }
}

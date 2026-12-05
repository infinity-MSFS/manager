// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! EFB documents: published manuals plus PDFs the user drops into their
//! documents folder, rasterised page by page with PDFium.
//!
//! Pages are JPEG: the in-sim browser cannot decode WebP. Each document is
//! cached under `<cache>/efb-docs/<id>/` as `source.pdf`, `page-<n>.jpg`
//! and a `pages` file holding the page count, so reopening is a file read.
//! A local PDF newer than its cache is rendered again.
//!
//! A JPEG has no links and no text, so a page's links, the document's table of
//! contents and what a search finds ([`find`]) are read out of the PDF when
//! asked for and sent beside it.

mod find;

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use infinity_efb_server::sources::{LOCAL_DOC_CATEGORY, sanitize_doc_id, scan_local_docs};
use infinity_efb_server::{
    DocBox, DocHits, DocLink, DocMeta, DocProvider, LinkTarget, OutlineEntry, ProviderError,
};
use infinity_providers::ContentProvider;
use pdfium_render::prelude::*;

/// Wide enough to zoom, small enough for the in-sim browser to paint fast.
const RENDER_WIDTH: i32 = 1280;
const JPEG_QUALITY: u8 = 85;

/// Every answer is broadcast to every client, and a broken outline can loop
/// back on itself, so both are cut off well past any real document.
const MAX_LINKS: usize = 1000;
const MAX_OUTLINE: usize = 5000;
const MAX_OUTLINE_DEPTH: usize = 16;

pub(crate) struct Docs {
    content: std::sync::Arc<dyn ContentProvider>,
    cache: PathBuf,
    user_dir: PathBuf,
    /// Folder holding the bundled PDFium library; `None` tries the system.
    pdfium_dir: Option<PathBuf>,
    texts: find::Texts,
}

impl Docs {
    pub(crate) fn new(
        content: std::sync::Arc<dyn ContentProvider>,
        cache: PathBuf,
        user_dir: PathBuf,
        pdfium_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            content,
            cache,
            user_dir,
            pdfium_dir,
            texts: find::Texts::default(),
        }
    }

    fn dir(&self, id: &str) -> Result<PathBuf, ProviderError> {
        sanitize_doc_id(id)
            .map(|id| self.cache.join(id))
            .ok_or_else(|| ProviderError::new("not_found", format!("bad document id {id:?}")))
    }

    fn local(&self, id: &str) -> Option<PathBuf> {
        scan_local_docs(&self.user_dir)
            .into_iter()
            .find(|d| d.id == id)
            .map(|d| d.path)
    }

    /// The PDF on disk: the user's own file, or a download of a published one.
    async fn source(&self, id: &str, dir: &Path) -> Result<PathBuf, ProviderError> {
        let user_dir = self.user_dir.clone();
        let wanted = id.to_owned();
        let local = blocking(move || {
            Ok(scan_local_docs(&user_dir)
                .into_iter()
                .find(|d| d.id == wanted)
                .map(|d| d.path))
        })
        .await?;
        if let Some(path) = local {
            return Ok(path);
        }
        let path = dir.join("source.pdf");
        if path.is_file() {
            return Ok(path);
        }
        let bytes = self
            .content
            .efb_doc(id)
            .await
            .map_err(|e| ProviderError::new("network", e.message))?;
        tokio::fs::create_dir_all(dir).await.map_err(io)?;
        let tmp = dir.join("source.pdf.tmp");
        tokio::fs::write(&tmp, bytes).await.map_err(io)?;
        tokio::fs::rename(&tmp, &path).await.map_err(io)?;
        Ok(path)
    }
}

#[async_trait]
impl DocProvider for Docs {
    async fn list(&self) -> Result<Vec<DocMeta>, ProviderError> {
        let published = match self.content.efb_docs().await {
            Ok(docs) => docs,
            Err(e) => {
                tracing::warn!(error = %e, "EFB documents unavailable");
                Vec::new()
            }
        };
        let user_dir = self.user_dir.clone();
        let local = blocking(move || Ok(scan_local_docs(&user_dir))).await?;
        Ok(published
            .into_iter()
            .map(|d| DocMeta {
                id: d.id,
                title: d.title,
                category: d.category,
            })
            .chain(local.into_iter().map(|d| DocMeta {
                id: d.id,
                title: d.title,
                category: LOCAL_DOC_CATEGORY.to_owned(),
            }))
            .collect())
    }

    async fn ensure(&self, id: &str) -> Result<usize, ProviderError> {
        let dir = self.dir(id)?;
        let source = self.source(id, &dir).await?;
        let marker = dir.join("pages");
        if fresh(&source, &marker) {
            if let Ok(text) = tokio::fs::read_to_string(&marker).await
                && let Ok(n) = text.trim().parse()
            {
                return Ok(n);
            }
        } else if self.local(id).is_some() {
            // The user's file changed: drop pages rendered from the old one.
            let _ = tokio::fs::remove_dir_all(&dir).await;
        }
        let lib = self.pdfium_dir.clone();
        let pages = blocking(move || count_pages(&source, lib.as_deref())).await?;
        tokio::fs::create_dir_all(&dir).await.map_err(io)?;
        tokio::fs::write(&marker, pages.to_string())
            .await
            .map_err(io)?;
        Ok(pages)
    }

    async fn page(&self, id: &str, page: usize) -> Result<PathBuf, ProviderError> {
        let dir = self.dir(id)?;
        let out = dir.join(format!("page-{page}.jpg"));
        if out.is_file() {
            return Ok(out);
        }
        let source = self.source(id, &dir).await?;
        let lib = self.pdfium_dir.clone();
        let target = out.clone();
        blocking(move || render_page(&source, page, &target, lib.as_deref())).await?;
        Ok(out)
    }

    async fn links(&self, id: &str, page: usize) -> Result<Vec<DocLink>, ProviderError> {
        let source = self.source(id, &self.dir(id)?).await?;
        let lib = self.pdfium_dir.clone();
        blocking(move || page_links(&source, page, lib.as_deref())).await
    }

    async fn outline(&self, id: &str) -> Result<Vec<OutlineEntry>, ProviderError> {
        let source = self.source(id, &self.dir(id)?).await?;
        let lib = self.pdfium_dir.clone();
        blocking(move || outline(&source, lib.as_deref())).await
    }

    async fn search(&self, id: &str, query: &str, from: usize) -> Result<DocHits, ProviderError> {
        let source = self.source(id, &self.dir(id)?).await?;
        self.texts
            .search(source, query, from, self.pdfium_dir.clone())
            .await
    }

    async fn marks(
        &self,
        id: &str,
        page: usize,
        query: &str,
    ) -> Result<Vec<Vec<DocBox>>, ProviderError> {
        let source = self.source(id, &self.dir(id)?).await?;
        let lib = self.pdfium_dir.clone();
        let query = query.to_owned();
        blocking(move || find::marks(&source, page, &query, lib.as_deref())).await
    }
}

/// The page count was recorded after the source last changed.
fn fresh(source: &Path, marker: &Path) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    matches!((modified(source), modified(marker)), (Some(s), Some(m)) if m >= s)
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ProviderError> + Send + 'static,
) -> Result<T, ProviderError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ProviderError::new("internal", e.to_string()))?
}

fn io(e: std::io::Error) -> ProviderError {
    ProviderError::new("io", e.to_string())
}

fn render_error(e: impl std::fmt::Display) -> ProviderError {
    ProviderError::new("render", e.to_string())
}

fn bind(lib_dir: Option<&Path>) -> Result<Pdfium, ProviderError> {
    let bundled = lib_dir.and_then(|d| {
        Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path(d)).ok()
    });
    let bindings = match bundled {
        Some(b) => b,
        None => Pdfium::bind_to_system_library()
            .map_err(|e| ProviderError::new("render", format!("PDFium is not available: {e}")))?,
    };
    Ok(Pdfium::new(bindings))
}

fn count_pages(pdf: &Path, lib_dir: Option<&Path>) -> Result<usize, ProviderError> {
    let pdfium = bind(lib_dir)?;
    let doc = pdfium.load_pdf_from_file(pdf, None).map_err(render_error)?;
    Ok(usize::from(doc.pages().len()))
}

fn render_config() -> PdfRenderConfig {
    PdfRenderConfig::new().set_target_width(RENDER_WIDTH)
}

/// The page image's size in pixels.
fn render_size(page: &PdfPage<'_>) -> (f64, f64) {
    let width = f64::from(RENDER_WIDTH);
    let shape = f64::from(page.height().value) / f64::from(page.width().value);
    (width, width * shape)
}

/// Links that lead to a page of this document or to the web. Anything else a
/// PDF can ask for (launch a program, open another file, run a script) is
/// not offered at all.
fn page_links(
    pdf: &Path,
    index: usize,
    lib_dir: Option<&Path>,
) -> Result<Vec<DocLink>, ProviderError> {
    let pdfium = bind(lib_dir)?;
    let doc = pdfium.load_pdf_from_file(pdf, None).map_err(render_error)?;
    let index = u16::try_from(index).map_err(render_error)?;
    let page = doc.pages().get(index).map_err(render_error)?;
    let config = render_config();
    let (width, height) = render_size(&page);
    Ok(page
        .links()
        .iter()
        .take(MAX_LINKS)
        .filter_map(|link| {
            let target = link_target(&link)?;
            let rect = link.rect().ok()?;
            // Through the render's own transform, so a rotated or cropped
            // page comes out where the image has it.
            let a = page
                .points_to_pixels(rect.left(), rect.top(), &config)
                .ok()?;
            let b = page
                .points_to_pixels(rect.right(), rect.bottom(), &config)
                .ok()?;
            let (x1, x2) = fractions(a.0, b.0, width);
            let (y1, y2) = fractions(a.1, b.1, height);
            (x2 > x1 && y2 > y1).then_some(DocLink {
                x: x1,
                y: y1,
                w: x2 - x1,
                h: y2 - y1,
                target,
            })
        })
        .collect())
}

/// Two pixel positions along one side, in order, as fractions on the page.
fn fractions(a: i32, b: i32, size: f64) -> (f32, f32) {
    let at = |p: i32| (f64::from(p) / size).clamp(0.0, 1.0) as f32;
    (at(a.min(b)), at(a.max(b)))
}

fn link_target(link: &PdfLink<'_>) -> Option<LinkTarget> {
    if let Some(page) = link.destination().and_then(|d| d.page_index().ok()) {
        return Some(LinkTarget::Page(usize::from(page) + 1));
    }
    let uri = link.action()?.as_uri_action()?.uri().ok()?;
    web_url(&uri).map(LinkTarget::Url)
}

fn web_url(uri: &str) -> Option<String> {
    let url = url::Url::parse(uri.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

fn outline(pdf: &Path, lib_dir: Option<&Path>) -> Result<Vec<OutlineEntry>, ProviderError> {
    let pdfium = bind(lib_dir)?;
    let doc = pdfium.load_pdf_from_file(pdf, None).map_err(render_error)?;
    let mut entries = Vec::new();
    walk_outline(doc.bookmarks().root(), 0, &mut entries);
    Ok(entries)
}

fn walk_outline(first: Option<PdfBookmark<'_>>, depth: usize, out: &mut Vec<OutlineEntry>) {
    let mut next = first;
    while let Some(entry) = next {
        if out.len() >= MAX_OUTLINE {
            return;
        }
        out.push(OutlineEntry {
            title: entry.title().unwrap_or_default().trim().to_owned(),
            depth,
            page: entry
                .destination()
                .and_then(|d| d.page_index().ok())
                .map(|p| usize::from(p) + 1),
        });
        if depth + 1 < MAX_OUTLINE_DEPTH {
            walk_outline(entry.first_child(), depth + 1, out);
        }
        next = entry.next_sibling();
    }
}

fn render_page(
    pdf: &Path,
    index: usize,
    out: &Path,
    lib_dir: Option<&Path>,
) -> Result<(), ProviderError> {
    let pdfium = bind(lib_dir)?;
    let doc = pdfium.load_pdf_from_file(pdf, None).map_err(render_error)?;
    let index = u16::try_from(index).map_err(render_error)?;
    let page = doc.pages().get(index).map_err(render_error)?;
    let rgb = page
        .render_with_config(&render_config())
        .map_err(render_error)?
        .as_image()
        .into_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(render_error)?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let tmp = out.with_extension("jpg.tmp");
    std::fs::write(&tmp, jpeg).map_err(io)?;
    std::fs::rename(&tmp, out).map_err(io)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A PDF of these objects, numbered from 1; the first is the catalog.
    pub(super) fn pdf(objects: &[&str]) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        let size = objects.len() + 1;
        out.extend(format!("xref\n0 {size}\n0000000000 65535 f \n").bytes());
        for at in offsets {
            out.extend(format!("{at:010} 00000 n \n").bytes());
        }
        out.extend(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes(),
        );
        out
    }

    /// Three pages of 600 x 800. Page 1 carries one link of each kind, page 2
    /// is turned a quarter, and the last outline entry points back at itself.
    fn sample() -> Vec<u8> {
        pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 600 800] >>",
            "<< /Type /Page /Parent 2 0 R /Annots [\
             << /Type /Annot /Subtype /Link /Rect [60 720 360 760] /Dest [4 0 R /XYZ 0 800 null] >>\
             << /Type /Annot /Subtype /Link /Rect [60 640 360 680] /A << /S /GoTo /D [5 0 R /Fit] >> >>\
             << /Type /Annot /Subtype /Link /Rect [60 560 360 600] /A << /S /URI /URI (https://example.com/a?b=c#d) >> >>\
             << /Type /Annot /Subtype /Link /Rect [60 480 360 520] /A << /S /URI /URI (file:///C:/Windows/notepad.exe) >> >>\
             << /Type /Annot /Subtype /Link /Rect [60 400 360 440] /A << /S /Launch /F (notepad.exe) >> >>\
             ] >>",
            "<< /Type /Page /Parent 2 0 R /Rotate 90 /Annots [\
             << /Type /Annot /Subtype /Link /Rect [0 0 60 80] /Dest [3 0 R /Fit] >> ] >>",
            "<< /Type /Page /Parent 2 0 R >>",
            "<< /Type /Outlines /First 7 0 R /Last 9 0 R /Count 2 >>",
            "<< /Title (Engines) /Parent 6 0 R /First 8 0 R /Last 8 0 R /Count 1 /Next 9 0 R >>",
            "<< /Title (Starting) /Parent 7 0 R /Dest [4 0 R /XYZ 0 800 null] >>",
            "<< /Title (Loop) /Parent 6 0 R /Dest [5 0 R /Fit] /Next 9 0 R >>",
        ])
    }

    pub(super) fn resources() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/desktop/resources")
    }

    fn near(a: &DocLink, x: f32, y: f32, w: f32, h: f32) -> bool {
        [(a.x, x), (a.y, y), (a.w, w), (a.h, h)]
            .iter()
            .all(|(a, b)| (a - b).abs() < 0.002)
    }

    #[test]
    #[ignore = "needs the PDFium library in apps/desktop/resources"]
    fn links_and_outline_are_read() {
        let dir = std::env::temp_dir().join(format!("infinity-efb-docs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.pdf");
        std::fs::write(&file, sample()).unwrap();
        let lib = resources();

        assert_eq!(count_pages(&file, Some(&lib)).unwrap(), 3);

        let links = page_links(&file, 0, Some(&lib)).unwrap();
        let targets: Vec<_> = links.iter().map(|l| l.target.clone()).collect();
        assert_eq!(
            targets,
            [
                LinkTarget::Page(2),
                LinkTarget::Page(3),
                LinkTarget::Url("https://example.com/a?b=c#d".into()),
            ],
            "a file: address and a program launch are not offered"
        );
        // PDF counts up from the bottom left; the image down from the top.
        assert!(near(&links[0], 0.1, 0.05, 0.5, 0.05), "{:?}", links[0]);

        // Turned a quarter clockwise, the bottom left corner is the top left.
        let turned = page_links(&file, 1, Some(&lib)).unwrap();
        assert!(near(&turned[0], 0.0, 0.0, 0.1, 0.1), "{:?}", turned[0]);
        assert!(page_links(&file, 2, Some(&lib)).unwrap().is_empty());
        assert!(page_links(&file, 3, Some(&lib)).is_err());

        let entries = outline(&file, Some(&lib)).unwrap();
        let head: Vec<_> = entries
            .iter()
            .take(3)
            .map(|e| (e.title.as_str(), e.depth, e.page))
            .collect();
        assert_eq!(
            head,
            [
                ("Engines", 0, None),
                ("Starting", 1, Some(2)),
                ("Loop", 0, Some(3)),
            ]
        );
        assert!(entries.len() <= MAX_OUTLINE);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_web_addresses_are_links() {
        assert_eq!(
            web_url(" https://example.com ").as_deref(),
            Some("https://example.com/")
        );
        for bad in [
            "file:///C:/x",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "page.html",
            "",
        ] {
            assert_eq!(web_url(bad), None, "{bad}");
        }
    }
}

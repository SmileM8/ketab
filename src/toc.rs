//! Table-of-contents entries shared by EPUB and PDF engines and the viewer.

/// One entry in a document's table of contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    /// Heading shown to the reader.
    pub title: String,
    /// Zero-based target page, clamped to the document's page range.
    pub page: usize,
    /// Nesting depth: 0 for top-level chapters, 1 for sections, and so on.
    pub depth: usize,
}

impl TocEntry {
    pub fn new(title: impl Into<String>, page: usize, depth: usize) -> Self {
        Self {
            title: title.into(),
            page,
            depth,
        }
    }
}

//! Shared in-document search types.
//!
//! Hits are expressed in display page units (the same coordinate system as
//! `Document::page_size`), so the viewer can overlay a highlight by scaling
//! each rectangle into the page's current screen rectangle. It works for
//! single-page, continuous-scroll and multi-page layouts without the text
//! engine knowing anything about the UI.

/// One occurrence of a query on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// Zero-based page index.
    pub page: usize,
    /// Highlight rectangles in display page units: `[x0, y0, x1, y1]`.
    pub rects: Vec<[f32; 4]>,
    /// Short plain-text excerpt around the match, suitable for the results UI.
    pub preview: String,
}

/// Number of Unicode scalar values in a string.
pub fn char_count(s: &str) -> usize {
    s.chars().count()
}

/// Collapse runs of whitespace to single spaces and trim. Search engines can
/// store/matching against this form while retaining their own geometry.
pub fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(c);
        }
    }
    out
}

/// Build a compact preview around a byte range of `text`.
pub fn preview_around(text: &str, start: usize, len: usize, max_chars: usize) -> String {
    let text = collapse_whitespace(text);
    if text.chars().count() <= max_chars {
        return text;
    }
    let start = start.min(text.len());
    let end = (start + len).min(text.len());
    let before = text[..start]
        .chars()
        .rev()
        .take(max_chars / 3)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    let matched = text[start..end].chars().take(max_chars).collect::<String>();
    let after_budget = max_chars.saturating_sub(char_count(&before) + char_count(&matched));
    let after: String = text[end..].chars().take(after_budget).collect();
    let mut out = String::new();
    if start > before.len() {
        out.push('…');
    }
    out.push_str(&before);
    out.push_str(&matched);
    out.push_str(&after);
    if end + after.len() < text.len() {
        out.push('…');
    }
    out
}

/// Locate all non-overlapping occurrences of `needle` in `haystack` using
/// Unicode-aware lowercase matching. Returns byte ranges. An empty needle
/// yields no matches.
#[allow(dead_code)]
pub fn find_all_ci(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let lower_hay: String = haystack.to_lowercase();
    let lower_needle: String = needle.to_lowercase();
    if lower_hay.is_ascii() && lower_needle.is_ascii() {
        let (hay, ndl) = (lower_hay.as_bytes(), lower_needle.as_bytes());
        if ndl.len() > hay.len() {
            return Vec::new();
        }
        // ASCII lowering preserves byte offsets, so these ranges index the
        // original UTF-8 string safely only at ASCII boundaries; callers of
        // this helper on mixed scripts should prefer `find_all_ci_ranges`.
        return hay
            .windows(ndl.len())
            .enumerate()
            .filter_map(|(i, w)| (w == ndl).then_some((i, i + ndl.len())))
            .collect();
    }
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(pos) = lower_hay[from..].find(&lower_needle) {
        let start = from + pos;
        let end = start + lower_needle.len();
        out.push((start, end));
        from = end.max(start + 1);
        if from > lower_hay.len() {
            break;
        }
        while from < lower_hay.len() && !lower_hay.is_char_boundary(from) {
            from += 1;
        }
    }
    out
}

/// The common case: plain case-insensitive substring search on an ASCII query.
/// Returns matches as byte ranges into the original string. For non-ASCII
/// queries/needles, matching works on the lowercased strings; callers that need
/// original offsets should build a folded string with per-char mapping.
#[allow(dead_code)]
pub fn count_matches_ci(haystack: &str, needle: &str) -> usize {
    find_all_ci(haystack, needle).len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_collapses() {
        assert_eq!(collapse_whitespace("  a\n\t b   c "), "a b c");
        assert_eq!(collapse_whitespace("   "), "");
    }

    #[test]
    fn ascii_search_is_case_insensitive() {
        assert_eq!(
            find_all_ci("The dune and DUNE.", "dune"),
            vec![(4, 8), (13, 17)]
        );
        assert!(find_all_ci("abc", "").is_empty());
        assert!(find_all_ci("abc", "abcd").is_empty());
    }

    #[test]
    fn preview_stays_short_and_marks_cut_edges() {
        let text = "one two three four five six seven eight nine ten";
        let preview = preview_around(text, 8, 5, 20);
        assert!(preview.chars().count() <= 22, "{preview}");
        assert!(preview.contains("three"), "{preview}");
    }
}

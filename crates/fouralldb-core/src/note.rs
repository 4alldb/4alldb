// SPDX-License-Identifier: AGPL-3.0-only
//! Notes: validation, NFC normalization and passage splitting (FR-11, FR-13).

use unicode_normalization::UnicodeNormalization;

/// Error for an invalid note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteError {
    /// The note has no letter or digit: empty, whitespace, punctuation, symbols, emoji (`4QL-NOTE-EMPTY`).
    Empty,
}

/// Validates a user note and returns it in Unicode NFC form.
pub fn normalize_note(text: &str) -> Result<String, NoteError> {
    if !text.chars().any(char::is_alphanumeric) {
        return Err(NoteError::Empty);
    }
    Ok(text.nfc().collect())
}

/// Splits a note into passages of about `words` words, with `overlap` words shared
/// between neighbours. A note with at most `words` words is one passage.
pub fn split_passages(text: &str, words: usize, overlap: usize) -> Vec<String> {
    let all: Vec<&str> = text.split_whitespace().collect();
    let words = words.max(1);
    if all.len() <= words {
        return vec![all.join(" ")];
    }
    let step = words.saturating_sub(overlap).max(1);
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let end = (start + words).min(all.len());
        out.push(all[start..end].join(" "));
        if end == all.len() {
            return out;
        }
        start += step;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(n: usize) -> String {
        (0..n)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    // @id TEST-UNIT-note-010 @fr FR-11 @surface UC-03-EXCEPTION-4A @type UNIT
    #[test]
    fn empty_or_blank_note_is_rejected() {
        for bad in ["", "   ", "\n\t  \r\n"] {
            assert_eq!(normalize_note(bad), Err(NoteError::Empty), "input {bad:?}");
        }
        assert_eq!(normalize_note("  ok  ").as_deref(), Ok("  ok  "));
    }

    // @id TEST-UNIT-note-012 @fr FR-11 @type UNIT
    // Rule: a note is meaningful iff it holds at least one Unicode letter or digit.
    #[test]
    fn note_needs_at_least_one_letter_or_digit() {
        for bad in [
            "...",
            "\u{1F600}",
            "\u{200B}",
            "- * ! ?",
            "\u{200B}\u{FE0F}",
            "\u{2014}\u{2026}",
        ] {
            assert_eq!(normalize_note(bad), Err(NoteError::Empty), "input {bad:?}");
        }
        for good in [
            "a",
            "7",
            "...a...",
            "\u{4E2D}\u{6587}",
            "caf\u{E9}",
            "\u{1F600} ok",
            "\u{0663}",
        ] {
            assert!(normalize_note(good).is_ok(), "input {good:?}");
        }
    }

    // @id TEST-UNIT-note-011 @fr FR-13 @type UNIT
    #[test]
    fn long_notes_split_into_overlapping_passages_that_cover_every_word() {
        for (n, expected_min, expected_max) in [(50, 1, 1), (200, 1, 1), (201, 2, 2), (1000, 5, 7)]
        {
            let text = words(n);
            let p = split_passages(&text, 200, 20);
            assert!(
                (expected_min..=expected_max).contains(&p.len()),
                "{n} words -> {} passages",
                p.len()
            );
            for passage in &p {
                assert!(passage.split_whitespace().count() <= 220);
            }
            let covered: std::collections::HashSet<&str> =
                p.iter().flat_map(|s| s.split_whitespace()).collect();
            assert_eq!(covered.len(), n, "every word appears in some passage");
            for pair in p.windows(2) {
                let last: Vec<&str> = pair[0].split_whitespace().collect();
                let first = pair[1].split_whitespace().next().unwrap_or_default();
                assert!(last.contains(&first), "neighbours overlap");
            }
        }
    }

    // @id TEST-UNIT-note-012 @fr FR-11 @type UNIT
    #[test]
    fn composed_and_decomposed_accents_normalize_to_the_same_text() {
        let composed = normalize_note("caf\u{e9}").unwrap_or_default();
        let decomposed = normalize_note("cafe\u{301}").unwrap_or_default();
        assert_eq!(composed, decomposed);
        assert_eq!(composed, "caf\u{e9}");
    }
}

//! Finding characters, words and sentences, with the segmenter of ICU4X.

use icu_segmenter::options::{SentenceBreakInvariantOptions, WordBreakInvariantOptions};
use icu_segmenter::{GraphemeClusterSegmenter, SentenceSegmenter, WordSegmenter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granularity {
    Grapheme,
    Word,
    Sentence,
}

/// Where a segment ends, and whether it is a word.
pub type Boundary = (u32, bool);

/// The ends of all segments of a text.
pub fn boundaries(text: &[u16], granularity: Granularity) -> Vec<Boundary> {
    // The first is the start of the text.
    let plain = |i: usize| (i as u32, false);
    match granularity {
        Granularity::Grapheme => {
            let segmenter = GraphemeClusterSegmenter::new();
            segmenter.segment_utf16(text).skip(1).map(plain).collect()
        }
        Granularity::Sentence => {
            let segmenter = SentenceSegmenter::new(SentenceBreakInvariantOptions::default());
            segmenter.segment_utf16(text).skip(1).map(plain).collect()
        }
        Granularity::Word => {
            let options = WordBreakInvariantOptions::default();
            #[cfg(feature = "dictionaries")]
            let segmenter = WordSegmenter::new_dictionary(options);
            #[cfg(not(feature = "dictionaries"))]
            let segmenter = WordSegmenter::new_for_non_complex_scripts(options);
            let all = segmenter.segment_utf16(text).iter_with_word_type().skip(1);
            let mut start = 0;
            let mut result = Vec::new();
            for (end, kind) in all {
                // The segmenter forgets the letter if marks follow it.
                let first = char::decode_utf16(text[start..end].iter().copied()).next();
                let is_letter = matches!(first, Some(Ok(c)) if c.is_alphabetic());
                result.push((end as u32, kind.is_word_like() || is_letter));
                start = end;
            }
            result
        }
    }
}

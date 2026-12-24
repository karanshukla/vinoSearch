//! How much of the model's document window a text takes, judged from its
//! characters. The tokenizer itself takes 1.5 s and 245 MB to load, and
//! documents are chunked in a child process per file.

use super::CHUNK_CHARS;
use std::ops::Add;

/// Tokens a chunk may take: the model reads `DOC_LEN` (256) and drops the
/// rest, and "title: NAME | text: " with the special tokens takes about 12.
const MAX_TOKENS: usize = 245;

/// Costs in tenths of a token, fitted to EmbeddingGemma's tokenizer over
/// Markdown, Rust, Python and message catalogues in 16 languages. English and
/// code come out up to 10% high, so few chunks are cut; Finnish, whose words
/// are split most, comes out a quarter low.
const TOKEN: usize = 10;
const LATIN_LETTERS_A_TOKEN: usize = 7;
const ACCENT: usize = 3;
const OTHER_ALPHABET: usize = 3;
const EAST_ASIAN: usize = 5;

/// What a text takes of a chunk. Sizes of whole lines add up to the size of
/// the lines together (pinned by `tests::lines_add_up`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    bytes: usize,
    tenths: usize,
}

impl Size {
    pub fn of(text: &str) -> Self {
        Self {
            bytes: text.len(),
            tenths: tenths(text),
        }
    }

    /// Whether a chunk this size is stored and embedded whole.
    pub fn fits(self) -> bool {
        self.bytes <= CHUNK_CHARS && self.tenths <= MAX_TOKENS * TOKEN
    }
}

impl Add for Size {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            tenths: self.tenths + other.tenths,
        }
    }
}

pub fn fits(text: &str) -> bool {
    Size::of(text).fits()
}

fn is_latin(c: char) -> bool {
    c.is_alphabetic() && matches!(c, '\0'..='\u{24f}' | '\u{1e00}'..='\u{1eff}')
}

fn tenths(text: &str) -> usize {
    let mut total = 0;
    let mut word = 0;
    let mut spaces = 0;
    let mut line_start = true;
    for c in text.chars() {
        if is_latin(c) {
            if word % LATIN_LETTERS_A_TOKEN == 0 {
                total += TOKEN;
            }
            word += 1;
            if !c.is_ascii() {
                total += ACCENT;
            }
        } else {
            word = 0;
            total += match c {
                '\n' => TOKEN,
                // One space joins the word after it, and an indent its newline.
                c if c.is_whitespace() => {
                    spaces += 1;
                    if spaces == 2 && !line_start { TOKEN } else { 0 }
                }
                '\0'..='\u{7f}' | '\u{2000}'..='\u{2dff}' => TOKEN,
                '\u{80}'..='\u{10ff}' => OTHER_ALPHABET,
                _ => EAST_ASIAN,
            };
        }
        if c == '\n' {
            line_start = true;
            spaces = 0;
        } else if !c.is_whitespace() {
            line_start = false;
            spaces = 0;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(text: &str) -> usize {
        tenths(text).div_ceil(TOKEN)
    }

    #[test]
    fn a_common_word_is_a_token_and_a_long_one_more() {
        assert_eq!(tokens("the quick brown fox"), 4);
        assert_eq!(tokens("internationalisation"), 3);
    }

    #[test]
    fn symbols_and_digits_are_a_token_each() {
        assert_eq!(tokens("| 12 |"), 4);
    }

    #[test]
    fn an_indent_is_free_and_a_gap_is_not() {
        assert_eq!(tokens("        x"), tokens("x"));
        assert_eq!(tokens("a    b"), tokens("a b") + 1);
    }

    #[test]
    fn lines_add_up() {
        let lines = ["fn main() {\n", "    let a = 1;  // one\n", "\n", "}\n"];
        let sum = lines
            .iter()
            .map(|l| Size::of(l))
            .fold(Size::default(), Size::add);
        assert_eq!(sum, Size::of(&lines.concat()));
    }

    #[test]
    fn prose_fills_a_chunk_by_bytes_and_symbols_by_tokens() {
        let prose = "seven letters word ".repeat(CHUNK_CHARS / 19);
        assert!(fits(&prose));
        let table = "| 1 | 2 ".repeat(CHUNK_CHARS / 8);
        assert!(table.len() <= CHUNK_CHARS && !fits(&table));
    }

    #[test]
    fn scripts_of_many_bytes_a_letter_are_held_by_bytes() {
        for letter in ["क", "ж", "語"] {
            assert!(fits(&letter.repeat(CHUNK_CHARS / letter.len())), "{letter}");
        }
    }
}

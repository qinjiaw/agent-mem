use jieba_rs::Jieba;
use once_cell::sync::Lazy;
use std::collections::HashSet;
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

pub const BILINGUAL_TOKENIZER_NAME: &str = "bilingual_cjk";

static JIEBA: Lazy<Jieba> = Lazy::new(Jieba::new);

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Tokenize text for both Tantivy and SQLite FTS5 search_tokens:
/// - True Chinese word segmentation via jieba-rs (cut_for_search)
/// - CJK bigrams for resilient substring recall on OOV/proper nouns
/// - Lowercased ASCII identifiers (plus sub-parts split on `-`/`_`)
pub fn tokenize_bilingual(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut buf = String::new();
    let mut mode: u8 = 0; // 0=other, 1=cjk, 2=ascii

    let flush = |mode: u8, buf: &mut String, out: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        if mode == 1 {
            // Chinese/CJK run: jieba search-mode segmentation + bigrams for OOV recall
            let mut local_seen: HashSet<String> = HashSet::new();
            for word in JIEBA.cut_for_search(buf, true) {
                let w = word.trim();
                if !w.is_empty() && local_seen.insert(w.to_string()) {
                    out.push(w.to_string());
                }
            }
            let chars: Vec<char> = buf.chars().collect();
            if chars.len() >= 2 {
                for win in chars.windows(2) {
                    let bg: String = win.iter().collect();
                    if local_seen.insert(bg.clone()) {
                        out.push(bg);
                    }
                }
            }
        } else if mode == 2 {
            let low = buf.to_ascii_lowercase();
            let trimmed = low.trim_matches(|c| c == '-' || c == '_');
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
                if trimmed.contains('-') || trimmed.contains('_') {
                    for part in trimmed.split(|c| c == '-' || c == '_') {
                        if part.len() >= 2 && part != trimmed {
                            out.push(part.to_string());
                        }
                    }
                }
            }
        }
        buf.clear();
    };

    for ch in text.chars() {
        let next_mode = if is_cjk(ch) {
            1
        } else if is_ascii_word(ch) {
            2
        } else {
            0
        };
        if next_mode != mode {
            flush(mode, &mut buf, &mut out);
            mode = next_mode;
        }
        if next_mode != 0 {
            buf.push(ch);
        }
    }
    flush(mode, &mut buf, &mut out);
    out
}

#[derive(Clone, Default)]
pub struct BilingualCjkTokenizer;

pub struct BilingualTokenStream {
    tokens: Vec<Token>,
    index: usize,
}

impl TokenStream for BilingualTokenStream {
    fn advance(&mut self) -> bool {
        if self.index < self.tokens.len() {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.tokens[self.index - 1]
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.tokens[self.index - 1]
    }
}

impl Tokenizer for BilingualCjkTokenizer {
    type TokenStream<'a> = BilingualTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let words = tokenize_bilingual(text);
        let mut tokens = Vec::with_capacity(words.len());
        let mut offset = 0usize;
        for (pos, w) in words.into_iter().enumerate() {
            let len = w.len();
            tokens.push(Token {
                offset_from: offset,
                offset_to: offset + len,
                position: pos,
                text: w,
                position_length: 1,
            });
            offset += len + 1;
        }
        BilingualTokenStream { tokens, index: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::tokenize_bilingual;

    #[test]
    fn tokenizes_cjk_words_bigrams_and_ascii_identifiers() {
        let toks = tokenize_bilingual("agent-mem 记忆架构设计");
        assert!(toks.contains(&"agent-mem".to_string()));
        assert!(toks.contains(&"agent".to_string()));
        assert!(toks.contains(&"mem".to_string()));
        assert!(toks.contains(&"记忆".to_string()));
        assert!(toks.contains(&"架构".to_string()));
    }
}

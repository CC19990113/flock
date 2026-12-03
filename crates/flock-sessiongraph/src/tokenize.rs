//! Chinese bigram + ASCII lowercase tokenizer for FTS5 indexing and querying.
//!
//! Rules:
//! - A run of BMP CJK ideographs becomes overlapping two-character tokens (`广告点击` -> `广告`, `告点`, `点击`),
//!   and a single-character run stays one token.
//! - A run of ASCII letters and digits becomes one lower-case token, truncated past 64 characters.
//!   `_` is deliberately not part of the run, so `codegraph_index` writes `codegraph` and `index`.
//! - Every other character is a separator and produces nothing.
//! - Tokens preserve document order, duplicates included.

/// Longest Latin/digit run kept as one token before it is truncated.
const MAX_LATIN_TOKEN_LENGTH: usize = 64;

/// A CJK ideograph in the BMP ranges (`3400..=4DBF`, `4E00..=9FFF`, `F900..=FAFF`).
fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff)
}

/// An ASCII letter or digit (`[A-Za-z0-9]`).
fn is_latin(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// Tokenize text into the stream written to `entry_fts.tokens` and compared against a query.
pub fn tokenize(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut tokens = Vec::new();
    let mut iter = text.char_indices().peekable();
    while let Some((start, first)) = iter.next() {
        if is_cjk(first) {
            let mut end = start + first.len_utf8();
            while let Some(&(next_at, next)) = iter.peek() {
                if !is_cjk(next) {
                    break;
                }
                end = next_at + next.len_utf8();
                iter.next();
            }
            let run: Vec<char> = text[start..end].chars().collect();
            if run.len() == 1 {
                tokens.push(run[0].to_string());
            } else {
                for pair in run.windows(2) {
                    tokens.push([pair[0], pair[1]].iter().collect());
                }
            }
        } else if is_latin(first) {
            let mut end = start + first.len_utf8();
            while let Some(&(next_at, next)) = iter.peek() {
                if !is_latin(next) {
                    break;
                }
                end = next_at + next.len_utf8();
                iter.next();
            }
            let token = text[start..end].to_ascii_lowercase();
            if token.len() > MAX_LATIN_TOKEN_LENGTH {
                tokens.push(token[..MAX_LATIN_TOKEN_LENGTH].to_owned());
            } else {
                tokens.push(token);
            }
        }
    }
    tokens
}

/// Join tokens the way the `entry_fts.tokens` column stores them.
pub fn joined(text: &str) -> String {
    tokenize(text).join(" ")
}

#[cfg(test)]
mod tests {
    use super::{tokenize, MAX_LATIN_TOKEN_LENGTH};

    #[test]
    fn expands_chinese_runs_to_overlapping_bigrams() {
        assert_eq!(tokenize("广告点击"), vec!["广告", "告点", "点击"]);
        assert_eq!(tokenize("广告"), vec!["广告"]);
        assert_eq!(tokenize("广"), vec!["广"]);
    }

    #[test]
    fn keeps_latin_runs_whole_and_lower_case() {
        assert_eq!(tokenize("广告SDK"), vec!["广告", "sdk"]);
        assert_eq!(tokenize("UPPER"), vec!["upper"]);
        assert_eq!(tokenize("广告Click"), vec!["广告", "click"]);
    }

    #[test]
    fn splits_on_underscore_like_fts5_unicode61() {
        assert_eq!(tokenize("codegraph_index"), vec!["codegraph", "index"]);
        assert_eq!(tokenize("adx_admin_backend"), vec!["adx", "admin", "backend"]);
    }

    #[test]
    fn keeps_document_order_across_mixed_runs() {
        assert_eq!(
            tokenize("我今天在改广告SDK"),
            vec!["我今", "今天", "天在", "在改", "改广", "广告", "sdk"]
        );
        assert_eq!(tokenize("a广b"), vec!["a", "广", "b"]);
    }

    #[test]
    fn drops_separators_and_empty_input() {
        assert_eq!(tokenize(""), Vec::<String>::new());
        assert_eq!(tokenize("  ,。!? \t\n"), Vec::<String>::new());
        assert_eq!(tokenize("--广告--"), vec!["广告"]);
    }

    #[test]
    fn truncates_overlong_latin_tokens_to_64() {
        let long = "a".repeat(MAX_LATIN_TOKEN_LENGTH + 10);
        let got = tokenize(&long);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].len(), MAX_LATIN_TOKEN_LENGTH);
    }
}

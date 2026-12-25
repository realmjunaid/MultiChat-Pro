/// Shortest text the trigram index can look up, in characters.
const TRIGRAM: usize = 3;

/// Brings text to one form, so that letter case and the way a Bangla letter was typed do not matter.
pub fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            // Invisible joiners; NUL would end an SQL string early.
            '\u{200c}' | '\u{200d}' | '\0' => {}
            // Letters with a dot below have both a one-character and a two-character form.
            '\u{09dc}' => folded.push_str("\u{09a1}\u{09bc}"),
            '\u{09dd}' => folded.push_str("\u{09a2}\u{09bc}"),
            '\u{09df}' => folded.push_str("\u{09af}\u{09bc}"),
            // So do the vowel signs o and au.
            '\u{09be}' if folded.ends_with('\u{09c7}') => {
                folded.pop();
                folded.push('\u{09cb}');
            }
            '\u{09d7}' if folded.ends_with('\u{09c7}') => {
                folded.pop();
                folded.push('\u{09cc}');
            }
            // Short searches fold every message, so the common letters skip the slow Unicode lookup.
            '\u{0980}'..='\u{09ff}' => folded.push(c),
            _ if c.is_ascii() => folded.push(c.to_ascii_lowercase()),
            _ => folded.extend(c.to_lowercase()),
        }
    }
    folded
}

/// FTS5 query for the exact text, or `None` when folded text is too short for the index.
pub fn index_query(folded: &str) -> Option<String> {
    (folded.chars().count() >= TRIGRAM).then(|| format!("\"{}\"", folded.replace('"', "\"\"")))
}

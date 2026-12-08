use sha2::{Digest, Sha256};

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A per-request fence tag such as `repository-3f2a9c01`, derived from the
/// content it fences. Content can contain `</repository>`; a tag derived from
/// the content itself is unknown to whoever wrote it, so it cannot be closed
/// early. Deterministic; if the content happens to contain a candidate, the
/// next one is used.
pub fn fence_tag(prefix: &str, content: &str) -> String {
    (0u32..)
        .map(|n| {
            let seed = if n == 0 { content.to_string() } else { format!("{content}\0{n}") };
            format!("{prefix}-{}", &sha256_hex(seed.as_bytes())[..8])
        })
        .find(|tag| !content.contains(tag.as_str()))
        .expect("an unbounded sequence of tags has one absent from the content")
}

pub fn now_rfc3339() -> String {
    rfc3339_fixed(time::OffsetDateTime::now_utc())
}

/// UTC with exactly nine fractional digits, so timestamps sort as text in
/// time order (the store orders by them). `Rfc3339` trims trailing zeros,
/// which makes `…44.73Z` sort after `…44.7382Z`.
pub fn rfc3339_fixed(t: time::OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    let fmt = time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:9]Z");
    t.format(&fmt).expect("formatting a UTC time cannot fail")
}

/// Model-written text made safe to print. A model (or repository content it
/// echoes) can emit escape sequences that clear the screen, rewrite earlier
/// lines, retitle the window, hide links (OSC 8) or write the clipboard
/// (OSC 52). Escape sequences are removed whole; other control characters
/// except newline and tab are dropped, as are bidirectional overrides and
/// isolates and zero-width characters (U+200B–U+200F, U+202A–U+202E,
/// U+2066–U+2069, U+FEFF), which can make displayed text differ from what
/// it says ("Trojan Source").
pub fn clean_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' => out.push(c),
            '\x1b' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut chars),
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\u{9d}' | '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Skip a CSI sequence's parameters through its final byte (`@`..=`~`).
fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for c in chars.by_ref() {
        if ('@'..='~').contains(&c) {
            break;
        }
    }
}

/// Skip an OSC/DCS-style string through BEL, ST (`ESC \`) or C1 ST.
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        match c {
            '\x07' | '\u{9c}' => break,
            '\x1b' => {
                if chars.peek() == Some(&'\\') {
                    chars.next();
                }
                break;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod timestamp_tests {
    use super::rfc3339_fixed;
    use time::macros::datetime;

    #[test]
    fn timestamps_sort_as_text_in_time_order() {
        let earlier = rfc3339_fixed(datetime!(2026-12-08 03:34:44.73 UTC));
        let later = rfc3339_fixed(datetime!(2026-12-08 03:34:44.7382 UTC));
        assert_eq!(earlier, "2026-12-08T03:34:44.730000000Z");
        assert!(earlier < later, "{earlier} should sort before {later}");
        assert_eq!(rfc3339_fixed(datetime!(2026-12-08 03:34:44 UTC)).len(), earlier.len());
    }
}

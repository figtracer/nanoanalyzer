//! Token budgets. A token is estimated as 4 bytes of UTF-8 text, rounded up: deterministic,
//! the same on every machine, and close to what tokenizers give for code.

/// The estimated tokens of a text.
pub fn tokens(text: &[u8]) -> usize {
    text.len().div_ceil(4)
}

/// The start of the line that ends a text cut to its budget. It is the same for every command.
pub const MARKER: &str = "# budget: cut";

/// The marker line: what was cut and how to get it.
pub fn marker(lines: usize, of: usize, cut_tokens: usize, budget: usize) -> String {
    format!(
        "{MARKER} {lines} of {of} lines ({cut_tokens} tokens) to fit {budget} tokens; \
         raise the budget for the rest\n"
    )
}

/// `text` if it fits in `budget` tokens; else its first whole lines that fit together with the
/// marker line, then the marker. A budget smaller than the marker gives the marker alone.
pub fn cut(text: &[u8], budget: usize) -> Vec<u8> {
    if tokens(text) <= budget {
        return text.to_vec();
    }
    let lines: Vec<&[u8]> = text.split_inclusive(|&b| b == b'\n').collect();
    // The marker's length depends on the numbers in it; this one is at least as long.
    let room = budget.saturating_sub(tokens(
        marker(lines.len(), lines.len(), text.len(), budget).as_bytes(),
    ));
    let mut kept = 0;
    let mut bytes = 0;
    for line in &lines {
        if tokens(&text[..bytes + line.len()]) > room {
            break;
        }
        bytes += line.len();
        kept += 1;
    }
    let mut out = text[..bytes].to_vec();
    if out.last().is_some_and(|&b| b != b'\n') {
        out.push(b'\n');
    }
    let rest = tokens(&text[bytes..]);
    out.extend_from_slice(marker(lines.len() - kept, lines.len(), rest, budget).as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_at_a_line_and_fits() {
        let text: String = (0..100)
            .map(|i| format!("line {i:03} of the text\n"))
            .collect();
        assert_eq!(cut(text.as_bytes(), 10_000), text.as_bytes());
        for budget in [40, 100, 333] {
            let out = cut(text.as_bytes(), budget);
            assert!(tokens(&out) <= budget, "{budget}: {}", tokens(&out));
            let out = String::from_utf8(out).unwrap();
            let (kept, last) = out.trim_end().rsplit_once('\n').unwrap();
            assert!(last.starts_with(MARKER), "{last}");
            assert!(text.starts_with(&format!("{kept}\n")));
            let n = kept.lines().count();
            assert!(last.starts_with(&format!("{MARKER} {} of 100 lines", 100 - n)));
        }
        let tiny = String::from_utf8(cut(text.as_bytes(), 1)).unwrap();
        assert!(tiny.starts_with(MARKER) && tiny.lines().count() == 1);
    }
}

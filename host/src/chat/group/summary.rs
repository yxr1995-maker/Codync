//! Bounded room-message summaries that retain both the beginning and the assignment/result tail.
//!
//! The room-message XML element already carries the message id as a retrieval handle. When a line is
//! too long for a member prompt, this helper keeps that handle useful by retaining the tail rather
//! than silently replacing the actionable end of a handoff with an ellipsis.

const MIDDLE_MARKER: &str =
    "\n[… middle omitted; use reply_to with the room message id to retrieve the full message …]\n";

/// Keeps a message within `max_bytes` while preserving its head and tail.
///
/// `max_bytes` is a byte bound, but both slices end on UTF-8 boundaries. The caller wraps the
/// returned value in the room-message element whose `id` is the retrieval handle.
pub(crate) fn head_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= MIDDLE_MARKER.len() {
        return prefix(text, max_bytes).to_owned();
    }

    let available = max_bytes - MIDDLE_MARKER.len();
    let head_bytes = available.div_ceil(2);
    let tail_bytes = available / 2;
    let head = prefix(text, head_bytes);
    let tail = suffix(text, tail_bytes);
    format!("{head}{MIDDLE_MARKER}{tail}")
}

fn prefix(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn suffix(text: &str, max_bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_head_and_tail_of_long_unicode_handoff() {
        let text = format!("HANDOFF_START\n{}\nFINAL_ASSIGNMENT: verify the result", "交接步骤。".repeat(600));
        let summary = head_tail(&text, 2_000);
        assert!(summary.len() <= 2_000);
        assert!(summary.starts_with("HANDOFF_START"));
        assert!(summary.contains("FINAL_ASSIGNMENT: verify the result"));
        assert!(summary.contains("reply_to"));
    }

    #[test]
    fn keeps_short_text_unchanged() {
        assert_eq!(head_tail("short", 2_000), "short");
    }
}

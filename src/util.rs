// Small shared helpers: clock and string clipping.

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Truncates to at most `max` bytes on a char boundary.
pub fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Truncates with a marker noting how much was cut.
pub fn clip_note(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let cut = s.len() - max;
    format!("{}\n…[truncated {cut} bytes]", clip(&s, max))
}

//! Notification display service of the engine: native OS notifications (`native`) and the
//! custom popup drawn natively with Slint (`popup`). Plugins with `notify.display` use it; the
//! policy (de-duplication, pause, style) lives in the notifications plugin.

pub mod native;
pub mod popup;

/// Untrusted text: drop control characters (keeping newlines and tabs) and cap the length.
pub fn clean_text(s: &str, max_chars: usize) -> String {
    s.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn clean_text_strips_controls() {
        assert_eq!(super::clean_text("a\u{1b}[31mb\nc", 100), "a[31mb\nc");
        assert_eq!(super::clean_text("abcdef", 3), "abc");
    }
}

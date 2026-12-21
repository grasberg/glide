//! Recognizes a provider's error that deserves its own explanation.

/// Google's answer to a request from a country it doesn't serve.
pub fn google_location_error(reason: &str) -> bool {
    let reason = reason.trim();
    let reason = reason.strip_suffix('.').unwrap_or(reason);
    reason.eq_ignore_ascii_case("User location is not supported for the API use")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_googles_own_sentence_counts() {
        assert!(google_location_error(" User location is not supported for the API use. "));
        assert!(!google_location_error("The page says: User location is not supported for the API use."));
    }
}

/// Usernames are 1-64 ASCII letters, digits, or underscores.
pub fn validate_username(username: &str) -> bool {
    !username.is_empty()
        && username.len() <= 64
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::validate_username;

    #[test]
    fn username_validation_matches_policy() {
        assert!(validate_username("alice_123"));
        assert!(validate_username(&"a".repeat(64)));
        assert!(!validate_username(""));
        assert!(!validate_username(&"a".repeat(65)));
        assert!(!validate_username("bad name"));
        assert!(!validate_username("bad-name"));
        assert!(!validate_username("中文"));
    }
}

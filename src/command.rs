/// Splits a user-typed kubectl argument string with POSIX shell quoting rules.
/// Nothing is interpreted or expanded; the words are passed as separate arguments.
pub fn split_args(s: &str) -> Result<Vec<String>, String> {
    match shlex::split(s) {
        None => Err("Close the quote or escape in your command.".into()),
        Some(words) if words.is_empty() => Err("Enter kubectl arguments.".into()),
        Some(words) => Ok(words),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quoted_args() {
        assert_eq!(
            split_args("get pods -l 'app=my app'").unwrap(),
            vec!["get", "pods", "-l", "app=my app"]
        );
        assert!(split_args("get 'pods").is_err());
        assert!(split_args("   ").is_err());
        assert_eq!(split_args("get \"a\\\"b\"").unwrap(), vec!["get", "a\"b"]);
    }
}

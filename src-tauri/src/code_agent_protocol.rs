//! Bounded, string-aware extraction of one typed JSON tool call from model output.
use serde::de::DeserializeOwned;

pub fn parse_tool<T: DeserializeOwned>(content: &str) -> Result<T, String> {
    if content.len() > 2 * 1024 * 1024 {
        return Err("tool response exceeds the 2 MB limit".into());
    }
    let mut start = None;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut candidates = 0usize;
    let mut parsed = None;
    // Why the last balanced object failed to deserialize. Without it a
    // structurally-wrong-but-valid JSON call reports the same opaque message
    // as prose, so neither the repair nudge nor the audit can say what to fix.
    let mut last_error: Option<String> = None;
    for (index, byte) in content.bytes().enumerate() {
        if start.is_none() {
            if byte == b'{' {
                start = Some(index);
                depth = 1;
                in_string = false;
                escaped = false;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    let lo = start.take().expect("object start exists");
                    candidates += 1;
                    if candidates > 128 {
                        return Err("too many JSON objects in tool response".into());
                    }
                    // Braces are ASCII, so these byte indices are UTF-8 boundaries.
                    match serde_json::from_str::<T>(&content[lo..=index]) {
                        Ok(tool) => {
                            if parsed.is_some() {
                                return Err("ambiguous response: emit exactly one tool call".into());
                            }
                            parsed = Some(tool);
                        }
                        Err(error) => last_error = Some(error.to_string()),
                    }
                }
            }
            _ => {}
        }
    }
    if start.is_some() {
        return Err("unterminated JSON object in tool response".into());
    }
    parsed.ok_or_else(|| match last_error {
        Some(reason) => format!("could not parse a tool-call JSON object ({reason})"),
        None => "could not parse a tool-call JSON object".into(),
    })
}

/// Every way [`parse_tool`] says "this reply is not a tool call". A run that
/// dies with one of these failed because the MODEL's output was unreadable,
/// not because the work was impossible — the one distinction the run-level
/// parse retry keys on, so an unrelated failure is never retried as a bad
/// reply (and never silently spends a second run).
pub const PARSE_FAILURE_MARKERS: [&str; 5] = [
    "could not parse a tool-call JSON object",
    "unterminated JSON object in tool response",
    "ambiguous response: emit exactly one tool call",
    "too many JSON objects in tool response",
    "tool response exceeds the 2 MB limit",
];

/// True when a failure message names an unusable model reply.
pub fn is_parse_failure(message: &str) -> bool {
    PARSE_FAILURE_MARKERS
        .iter()
        .any(|marker| message.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[serde(tag = "intent", rename_all = "snake_case")]
    enum Tool {
        Finalize { summary: String },
        WriteFiles { files: Vec<File> },
    }
    #[derive(Debug, Deserialize)]
    struct File {
        rel_path: String,
        content: String,
    }

    #[test]
    fn skips_malformed_prose_object_without_discarding_valid_call() {
        let tool = parse_tool::<Tool>("noise {not-json} more noise {\"intent\":\"write_files\",\"files\":[{\"rel_path\":\"a.cs\",\"content\":\"//\"}]}").unwrap();
        match tool {
            Tool::WriteFiles { files } => {
                assert_eq!(files.len(), 1);
                assert_eq!(files[0].rel_path, "a.cs");
                assert_eq!(files[0].content, "//");
            }
            _ => panic!("expected write call"),
        }
    }

    #[test]
    fn ignores_braces_and_escaped_quotes_in_strings_and_preserves_unicode() {
        let tool = parse_tool::<Tool>(
            r#"```json
{"intent":"finalize","summary":"سلام { \"quoted\" }"}
```"#,
        )
        .unwrap();
        match tool {
            Tool::Finalize { summary } => assert_eq!(summary, "سلام { \"quoted\" }"),
            _ => panic!("expected finalize"),
        }
    }

    #[test]
    fn rejects_multiple_valid_calls_and_partial_trailing_objects() {
        let call = r#"{"intent":"finalize","summary":"done"}"#;
        assert!(parse_tool::<Tool>(&format!("{call} {call}")).is_err());
        assert!(parse_tool::<Tool>(&format!("{call} {{unfinished")).is_err());
        assert!(parse_tool::<Tool>("just words").is_err());
    }

    #[test]
    fn reports_why_a_balanced_object_is_not_a_valid_call() {
        let error = parse_tool::<Tool>(r#"{"intent":"finalize","summary":["a","b"]}"#).unwrap_err();
        assert!(
            error.starts_with("could not parse a tool-call JSON object"),
            "{error}"
        );
        assert!(
            error.contains("invalid type") && error.contains("expected a string"),
            "the parser must name the field's type problem: {error}"
        );
    }

    #[test]
    fn recognises_every_unreadable_reply_phrasing() {
        assert!(is_parse_failure(
            "could not parse a tool-call JSON object (expected value at line 1)"
        ));
        assert!(is_parse_failure(
            "unterminated JSON object in tool response"
        ));
        assert!(is_parse_failure(
            "ambiguous response: emit exactly one tool call"
        ));
        assert!(is_parse_failure("too many JSON objects in tool response"));
        assert!(is_parse_failure("tool response exceeds the 2 MB limit"));
        // The run-level retry sees the wrapped form the step loop records.
        assert!(is_parse_failure(
            "could not parse a tool-call JSON object (the reply began: \"sure!\") (repair retries exhausted: 4 unusable replies this run, limit 4)"
        ));
    }

    #[test]
    fn leaves_other_failures_alone() {
        assert!(!is_parse_failure(
            "Model response timed out after 120 seconds."
        ));
        assert!(!is_parse_failure(
            "step limit reached (12); partial progress saved"
        ));
        assert!(!is_parse_failure(
            "provider openai error_type=rate_limit message=quota exceeded"
        ));
        assert!(!is_parse_failure("The user denied this command."));
        assert!(!is_parse_failure(""));
    }

    #[test]
    fn enforces_response_size_and_candidate_count() {
        assert!(parse_tool::<Tool>(&"x".repeat(2 * 1024 * 1024 + 1)).is_err());
        assert!(parse_tool::<Tool>(&"{invalid}".repeat(129)).is_err());
    }
}

//! Web research for chat replies: search the web and read the top pages so
//! the answer comes from fresh sources instead of model memory (the
//! "search → good research → reply" behaviour).
//!
//! The HTML helpers are pure and unit-tested; the network side is
//! best-effort — an offline device gets an empty report and the model
//! answers from what it knows. No API key required: DuckDuckGo's HTML
//! endpoint and plain page fetches.

use serde::Serialize;
use std::time::Duration;

/// How many top results are actually read (not just listed).
pub const MAX_SOURCES: usize = 3;
/// Cap per source so one page can't flood the prompt.
pub const EXCERPT_CHARS: usize = 1200;
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const USER_AGENT: &str = "NexoraGameStudio/0.2 (+local research)";

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceExcerpt {
    pub title: String,
    pub url: String,
    pub excerpt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchReport {
    pub query: String,
    pub results: Vec<SearchResult>,
    pub sources: Vec<SourceExcerpt>,
}

// -----------------------------------------------------------------------
// Pure helpers
// -----------------------------------------------------------------------

/// Decode the few HTML entities DuckDuckGo emits in titles/snippets.
pub fn unescape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find(';') else {
            out.push_str(rest);
            return out;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "nbsp" => Some(' '),
            "#39" | "#x27" | "apos" => Some('\''),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Percent-decode a URL fragment (`%3A` → `:`, `+` → space).
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'+' => {
                out.push(b' ');
                idx += 1;
            }
            b'%' if idx + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[idx + 1..idx + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        idx += 3;
                    }
                    Err(_) => {
                        out.push(bytes[idx]);
                        idx += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                idx += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Percent-encode a query for a URL (UTF-8 safe).
pub fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// One `<a …>text</a>` slice: (href, class, text).
fn anchor_slices(html: &str) -> Vec<(String, String, String)> {
    let mut slices = Vec::new();
    let mut rest = html;
    while let Some(open) = rest.find("<a") {
        rest = &rest[open..];
        let Some(tag_end) = rest.find('>') else { break };
        let tag = &rest[..tag_end];
        let Some(close) = rest.find("</a>") else {
            break;
        };
        let text = unescape_html(&strip_tags(&rest[tag_end + 1..close]));
        let attr = |name: &str| {
            let needle = format!("{name}=\"");
            tag.find(&needle)
                .map(|at| {
                    let value_start = at + needle.len();
                    tag[value_start..]
                        .find('"')
                        .map(|end| tag[value_start..value_start + end].to_string())
                        .unwrap_or_default()
                })
                .unwrap_or_default()
        };
        slices.push((attr("href"), attr("class"), text.trim().to_string()));
        rest = &rest[close + 4..];
    }
    slices
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => {
                // Tag boundaries are word boundaries: `</h1><p>` must not
                // glue "more" and "Body" into "moreBody".
                if !in_tag && !out.is_empty() && !out.ends_with(char::is_whitespace) {
                    out.push(' ');
                }
                in_tag = true;
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// A DuckDuckGo redirect href (`//duckduckgo.com/l/?uddg=…`) resolves to the
/// real target URL; anything else is already a direct link.
pub fn resolve_ddg_href(href: &str) -> String {
    if let Some(start) = href.find("uddg=") {
        let encoded = &href[start + 5..];
        let end = encoded.find('&').unwrap_or(encoded.len());
        let decoded = percent_decode(&encoded[..end]);
        if decoded.starts_with("http") {
            return decoded;
        }
    }
    href.to_string()
}

/// Parse DuckDuckGo HTML results into title/url/snippet rows. Pure — feed it
/// a saved page in tests. Misses are tolerated: malformed rows are skipped.
pub fn parse_ddg_results(html: &str) -> Vec<SearchResult> {
    let mut results: Vec<SearchResult> = Vec::new();
    let mut pending: Option<SearchResult> = None;
    for (href, class, text) in anchor_slices(html) {
        if class.contains("result__a") {
            if let Some(done) = pending.take() {
                results.push(done);
            }
            pending = Some(SearchResult {
                title: text,
                url: resolve_ddg_href(&href),
                snippet: String::new(),
            });
        } else if class.contains("result__snippet")
            && let Some(row) = pending.as_mut()
        {
            row.snippet = text;
        }
    }
    if let Some(done) = pending.take() {
        results.push(done);
    }
    results.retain(|row| row.url.starts_with("http"));
    results
}

/// Readable text from a fetched page: scripts/styles dropped, tags stripped,
/// whitespace collapsed, capped at [`EXCERPT_CHARS`].
pub fn extract_page_text(html: &str) -> String {
    let mut cleaned = String::with_capacity(html.len());
    let mut rest = html;
    // Drop <script>…</script> and <style>…</style> blocks entirely.
    loop {
        let lower = rest.to_ascii_lowercase();
        let candidates = [lower.find("<script"), lower.find("<style")]
            .into_iter()
            .flatten();
        let Some(next) = candidates.min() else {
            cleaned.push_str(rest);
            break;
        };
        cleaned.push_str(&rest[..next]);
        let closing = if lower[next..].starts_with("<script") {
            "</script>"
        } else {
            "</style>"
        };
        rest = match lower[next..].find(closing) {
            Some(end) => &rest[next + end + closing.len()..],
            None => break,
        };
    }
    let text = unescape_html(&strip_tags(&cleaned));
    let mut out = String::new();
    let mut last_space = true;
    for c in text.chars() {
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(c);
            last_space = false;
        }
        if out.len() >= EXCERPT_CHARS {
            break;
        }
    }
    out.trim().to_string()
}

// -----------------------------------------------------------------------
// Query heuristic
// -----------------------------------------------------------------------

/// Should this chat message get a web look-up first? Questions, comparisons
/// and anything time-sensitive ("latest", "current", "best") do; plain
/// commands ("make a car controller") do not.
pub fn is_research_query(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() < 12 || trimmed.chars().count() > 600 {
        return false;
    }
    if trimmed.ends_with('?') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    [
        "latest",
        "current",
        "best ",
        "top ",
        "compare",
        " vs ",
        " vs.",
        "difference",
        "what is",
        "what are",
        "how does",
        "how do",
        "why ",
        "who ",
        "when ",
        "where ",
        "search",
        "research",
        "review of",
        "worth it",
        "price",
        "pricing",
        "alternative",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

// -----------------------------------------------------------------------
// Network side
// -----------------------------------------------------------------------

async fn fetch(url: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    response.text().await.map_err(|error| error.to_string())
}

/// Search the web and read the top [`MAX_SOURCES`] pages. Best-effort: any
/// failure just shrinks the report.
pub async fn research(query: &str, max_sources: usize) -> ResearchReport {
    let mut report = ResearchReport {
        query: query.to_string(),
        ..Default::default()
    };
    let Ok(html) = fetch(&format!(
        "https://html.duckduckgo.com/html/?q={}",
        percent_encode(query)
    ))
    .await
    else {
        return report;
    };
    report.results = parse_ddg_results(&html);
    for result in report
        .results
        .iter()
        .take(max_sources.clamp(1, MAX_SOURCES))
    {
        let Ok(page) = fetch(&result.url).await else {
            continue;
        };
        let excerpt = extract_page_text(&page);
        if excerpt.is_empty() {
            continue;
        }
        report.sources.push(SourceExcerpt {
            title: result.title.clone(),
            url: result.url.clone(),
            excerpt,
        });
    }
    report
}

/// The research, formatted for injection into an LLM prompt.
pub fn render_for_prompt(report: &ResearchReport) -> String {
    if report.results.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "Web research for \"{}\" (fresh results — prefer these over memory, and cite the sources you used):\n",
        report.query
    );
    for (index, source) in report.sources.iter().enumerate() {
        out.push_str(&format!(
            "\n[{}] {} ({})\n{}\n",
            index + 1,
            source.title,
            source.url,
            source.excerpt
        ));
    }
    if report.sources.is_empty() {
        for result in report.results.iter().take(MAX_SOURCES) {
            out.push_str(&format!(
                "\n- {} ({}) — {}\n",
                result.title, result.url, result.snippet
            ));
        }
    }
    out
}

/// Research-augmented prompt for planner-style entry points: the prompt
/// unchanged when offline or not research-shaped, otherwise the findings
/// appended behind a separator.
pub async fn augmented_prompt(prompt: &str) -> String {
    if !is_research_query(prompt) || !crate::connectivity::is_online().await {
        return prompt.to_string();
    }
    let note = render_for_prompt(&research(prompt, MAX_SOURCES).await);
    if note.is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}\n\n---\n{note}")
    }
}

// -----------------------------------------------------------------------
// Tauri command
// -----------------------------------------------------------------------

/// Run one web research pass (search + read top pages).
#[tauri::command]
pub async fn web_research(
    query: String,
    max_sources: Option<usize>,
) -> Result<ResearchReport, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("query is empty".to_string());
    }
    Ok(research(trimmed, max_sources.unwrap_or(MAX_SOURCES)).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"<html><body>
      <div class="result">
        <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fbest-free-models&amp;rut=abc">Best free &amp; open models</a>
        <a class="result__snippet" href="x">A ranked list of the top free models.</a>
      </div>
      <div class="result">
        <a rel="nofollow" class="result__a" href="https://direct.example.org/page">Direct link title</a>
        <a class="result__snippet" href="x">Second snippet here.</a>
      </div>
      <a class="unrelated" href="https://noise.example">not a result</a>
    </body></html>"#;

    #[test]
    fn parses_ddg_results_with_unwrapped_urls_and_entities() {
        let results = parse_ddg_results(FIXTURE);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "Best free & open models");
        assert_eq!(results[0].url, "https://example.com/best-free-models");
        assert_eq!(results[0].snippet, "A ranked list of the top free models.");
        assert_eq!(results[1].url, "https://direct.example.org/page");
        assert_eq!(results[1].snippet, "Second snippet here.");
        assert!(parse_ddg_results("<html>no results</html>").is_empty());
    }

    #[test]
    fn extracts_readable_page_text() {
        let page = "<html><head><style>.a{color:red}</style><script>let x = 1;</script></head>
                    <body><h1>Title &amp; more</h1><p>Body   text\n\twith   spacing.</p></body></html>";
        assert_eq!(
            extract_page_text(page),
            "Title & more Body text with spacing."
        );
        let huge = format!("<p>{}</p>", "x".repeat(5000));
        assert!(extract_page_text(&huge).len() <= EXCERPT_CHARS);
    }

    #[test]
    fn url_codecs_round_trip() {
        assert_eq!(percent_decode("a%20b%3Fc+d"), "a b?c d");
        assert_eq!(percent_encode("q: free models"), "q%3A+free+models");
        assert_eq!(
            resolve_ddg_href("//x/l/?uddg=https%3A%2F%2Fe.com%2F"),
            "https://e.com/"
        );
        assert_eq!(
            resolve_ddg_href("https://plain.example"),
            "https://plain.example"
        );
    }

    #[test]
    fn research_heuristic_catches_questions_but_not_commands() {
        assert!(is_research_query(
            "What are the best free coding models right now?"
        ));
        assert!(is_research_query("latest free video generation API"));
        assert!(is_research_query(
            "compare qwen3-coder and deepseek for game code"
        ));
        assert!(!is_research_query("make a car controller script"));
        assert!(!is_research_query("hi"));
        assert!(!is_research_query(&"a".repeat(700)));
    }

    #[test]
    fn prompt_render_lists_sources_and_cites_them() {
        let report = ResearchReport {
            query: "free models".into(),
            results: vec![SearchResult {
                title: "T".into(),
                url: "https://e.com".into(),
                snippet: "S".into(),
            }],
            sources: vec![SourceExcerpt {
                title: "T".into(),
                url: "https://e.com".into(),
                excerpt: "E".into(),
            }],
        };
        let rendered = render_for_prompt(&report);
        assert!(rendered.contains("free models"));
        assert!(rendered.contains("https://e.com"));
        assert!(rendered.contains("cite the sources"));
        assert_eq!(render_for_prompt(&ResearchReport::default()), "");
    }
}

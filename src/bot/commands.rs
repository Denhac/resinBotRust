//! What a mention asks for: keywords, and words that pick printers. The help text is built
//! from the same keyword lists, so it can't drift from the parser.

use std::sync::LazyLock;

use regex::Regex;

use crate::printers::Printer;

/// Any of these asks for a camera frame with the status.
const SCREENSHOT: &[&str] = &["cam", "picture", "screenshot", "snapshot", "webcam"];
/// These just name the default action; recognized so they aren't taken for printer names.
const STATUS: &[&str] = &["all", "status"];
const HELP: &[&str] = &["commands", "help", "usage"];
// Each list in alphabetical order, as the help text shows it.
const REFRESH: &[&str] = &["rediscover", "refresh", "rescan"];

#[allow(clippy::expect_used)] // constant patterns, compiled in the tests
// Slack shows mentions, links and channels as <...>; none of them is a printer's name.
static ENTITY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").expect("a valid pattern"));
#[allow(clippy::expect_used)]
// Inner dots and dashes are kept, so an IP or a hyphenated name stays one word, but not
// trailing ones: "left." must still match "resin-left".
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-z0-9](?:[a-z0-9._-]*[a-z0-9])?").expect("a valid pattern"));

#[derive(Debug, Default, PartialEq)]
pub struct Command {
    pub help: bool,
    pub refresh: bool,
    pub screenshot: bool,
    /// Every other word, once each: a printer matches if its name, model or IP contains
    /// any of them, case-insensitively.
    pub filters: Vec<String>,
}

pub fn parse(text: &str) -> Command {
    let text = ENTITY.replace_all(text, " ").to_lowercase();
    let words: Vec<&str> = WORD.find_iter(&text).map(|m| m.as_str()).collect();
    let any_of = |keywords: &[&str]| words.iter().any(|w| keywords.contains(w));
    let mut filters: Vec<String> = Vec::new();
    for word in &words {
        let keyword = [SCREENSHOT, STATUS, HELP, REFRESH]
            .iter()
            .any(|k| k.contains(word));
        if !keyword && !filters.iter().any(|f| f == word) {
            filters.push((*word).to_owned());
        }
    }
    Command {
        help: any_of(HELP),
        refresh: any_of(REFRESH),
        screenshot: any_of(SCREENSHOT),
        filters,
    }
}

fn keyword_list(keywords: &[&str]) -> String {
    keywords
        .iter()
        .map(|k| format!("`{k}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn help_text() -> String {
    [
        ":resin-printer: *resinBot* — mention me with optional keywords.".to_owned(),
        String::new(),
        format!(
            "*Status* — just mention me (or say {}) for every printer's status.",
            keyword_list(STATUS)
        ),
        format!(
            "*Snapshot* — add {} to include a camera frame.",
            keyword_list(SCREENSHOT)
        ),
        "*Pick printers* — any other word filters by printer name, model, or IP. Matching is \
         case-insensitive and partial, and multiple terms are combined (any match wins)."
            .to_owned(),
        format!(
            "*Refresh* — {} re-scans the network for printers: finds ones turned on since \
             startup, reconnects dropped ones, and forgets ones that are gone.",
            keyword_list(REFRESH)
        ),
        format!("*Help* — {}.", keyword_list(HELP)),
        String::new(),
        "_Examples:_".to_owned(),
        "• `@resinBot` — status for all printers".to_owned(),
        "• `@resinBot left` — status for printers whose name contains \"left\"".to_owned(),
        "• `@resinBot cam left right` — snapshots from both printers".to_owned(),
        "• `@resinBot refresh` — look for new or missing printers".to_owned(),
    ]
    .join("\n")
}

/// Whether any filter appears in the printer's name, model or IP. No filters match all.
pub fn matches(printer: &Printer, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    let haystack = [
        printer.name.clone(),
        printer.machine_name.clone(),
        Some(printer.ip.to_string()),
    ]
    .into_iter()
    .flatten()
    .map(|s| s.to_lowercase())
    .collect::<Vec<_>>()
    .join(" ");
    filters.iter().any(|f| haystack.contains(f.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::golden;

    #[test]
    fn parses_as_the_python_did() {
        for case in golden("commands.json").1.as_array().unwrap() {
            let ours = parse(case["text"].as_str().unwrap());
            let filters: Vec<String> = case["filters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f.as_str().unwrap().to_owned())
                .collect();
            let theirs = Command {
                help: case["help"].as_bool().unwrap(),
                refresh: case["refresh"].as_bool().unwrap(),
                screenshot: case["screenshot"].as_bool().unwrap(),
                filters,
            };
            assert_eq!(ours, theirs, "{:?}", case["text"]);
        }
    }

    #[test]
    fn help_matches_the_python() {
        assert_eq!(help_text(), golden("misc.json").1["help"].as_str().unwrap());
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! Markdown documentation extraction: front matter, sections, links and requirement mentions.

use serde_json::{Map, Value, json};

/// One Markdown document.
#[derive(Debug, Default, Clone)]
pub(crate) struct DocExtract {
    pub title: String,
    pub front_matter: Map<String, Value>,
    pub sections: Vec<Section>,
    pub internal_links: Vec<String>,
    pub external_links: Vec<String>,
    pub mentions_fr: Vec<String>,
    pub mentions_nfr: Vec<String>,
    pub mentions_adr: Vec<String>,
}

/// One heading and its line span.
#[derive(Debug, Clone)]
pub(crate) struct Section {
    pub heading: String,
    pub level: usize,
    pub line: usize,
    pub chars: usize,
}

fn ids_with_prefix(text: &str, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let p = prefix.as_bytes();
    let mut i = 0;
    while i + p.len() <= bytes.len() {
        if &bytes[i..i + p.len()] == p {
            let start = i;
            let mut j = i + p.len();
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + p.len() {
                let id = format!("{prefix}{}", &text[i + p.len()..j]);
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            i = j.max(start + 1);
        } else {
            i += 1;
        }
    }
    out.sort();
    out
}

/// Extracts the structure of a Markdown document.
pub(crate) fn extract(text: &str) -> DocExtract {
    let mut out = DocExtract::default();
    let lines: Vec<&str> = text.lines().collect();
    let mut start = 0usize;
    if lines.first().map(|l| l.trim()) == Some("---")
        && let Some(end) = lines.iter().skip(1).position(|l| l.trim() == "---")
    {
        for line in &lines[1..=end] {
            if let Some((k, v)) = line.split_once(':') {
                out.front_matter.insert(
                    k.trim().to_owned(),
                    json!(v.trim().trim_matches('"').to_owned()),
                );
            }
        }
        start = end + 2;
    }
    let mut current: Option<Section> = None;
    for (idx, line) in lines.iter().enumerate().skip(start) {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let level = trimmed.chars().take_while(|c| *c == '#').count();
            if (1..=6).contains(&level) && trimmed.chars().nth(level) == Some(' ') {
                if let Some(s) = current.take() {
                    out.sections.push(s);
                }
                let heading = trimmed[level + 1..].trim().to_owned();
                if out.title.is_empty() && level == 1 {
                    out.title = heading.clone();
                }
                current = Some(Section {
                    heading,
                    level,
                    line: idx + 1,
                    chars: 0,
                });
                continue;
            }
        }
        if let Some(s) = current.as_mut() {
            s.chars += line.trim().chars().count();
        }
    }
    if let Some(s) = current {
        out.sections.push(s);
    }
    let mut rest = text;
    while let Some(pos) = rest.find("](") {
        rest = &rest[pos + 2..];
        let Some(end) = rest.find(')') else { break };
        let target = rest[..end].split_whitespace().next().unwrap_or("");
        if target.is_empty() {
            continue;
        }
        if target.starts_with("http://") || target.starts_with("https://") {
            if !out.external_links.iter().any(|x| x == target) {
                out.external_links.push(target.to_owned());
            }
        } else if !target.starts_with("mailto:") && !out.internal_links.iter().any(|x| x == target)
        {
            out.internal_links.push(target.to_owned());
        }
        rest = &rest[end + 1..];
    }
    out.mentions_fr = ids_with_prefix(text, "FR-");
    out.mentions_nfr = ids_with_prefix(text, "NFR-");
    out.mentions_adr = ids_with_prefix(text, "ADR-");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // @id TEST-UNIT-codebase-docs-002 @fr FR-131 @type UNIT
    #[test]
    fn markdown_front_matter_sections_links_and_mentions_are_extracted() {
        let md = "---\ntitle: Guide\n---\n# Guide\ntext FR-010 NFR-02 ADR-0049\n## Install\n[here](docs/x.md) [web](https://example.com)\n";
        let d = extract(md);
        assert_eq!(d.title, "Guide");
        assert_eq!(d.front_matter["title"], json!("Guide"));
        assert!(
            d.sections
                .iter()
                .any(|s| s.heading == "Install" && s.level == 2)
        );
        assert_eq!(d.internal_links, vec!["docs/x.md"]);
        assert_eq!(d.external_links, vec!["https://example.com"]);
        assert!(d.mentions_fr.contains(&"FR-010".to_owned()));
        assert!(d.mentions_nfr.contains(&"NFR-02".to_owned()));
        assert!(d.mentions_adr.contains(&"ADR-0049".to_owned()));
    }
}

// SPDX-License-Identifier: MIT

use crate::controls::RowSpec;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    tokens: Box<[String]>,
}

impl SearchQuery {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        let tokens: Vec<String> = trimmed.split_whitespace().map(lowercase_token).collect();
        Self {
            tokens: tokens.into_boxed_slice(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    #[must_use]
    pub fn tokens(&self) -> &[String] {
        &self.tokens
    }

    #[must_use]
    pub fn matches_text(&self, text: &str) -> bool {
        self.tokens.iter().all(|tok| contains_icase(text, tok))
    }

    #[must_use]
    pub fn matches_fields(&self, fields: &[&str]) -> bool {
        self.tokens
            .iter()
            .all(|tok| fields.iter().any(|field| contains_icase(field, tok)))
    }

    #[must_use]
    pub fn matches_any(&self, mut fields: impl FnMut(&str) -> bool) -> bool {
        self.tokens.iter().all(|tok| fields(tok))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SearchMeta {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub aliases: &'static str,
}

impl SearchMeta {
    #[must_use]
    pub const fn new(
        id: &'static str,
        label: &'static str,
        description: &'static str,
        aliases: &'static str,
    ) -> Self {
        Self {
            id,
            label,
            description,
            aliases,
        }
    }

    #[must_use]
    pub const fn row_spec(self) -> RowSpec<'static> {
        RowSpec::new(self.id, self.label, self.description)
    }

    #[must_use]
    pub fn matches(self, query: &SearchQuery) -> bool {
        query.matches_fields(&[self.label, self.description, self.aliases])
    }

    #[must_use]
    pub fn matches_with(self, query: &SearchQuery, extra: &[&str]) -> bool {
        query.matches_any(|tok| {
            contains_icase(self.label, tok)
                || contains_icase(self.description, tok)
                || contains_icase(self.aliases, tok)
                || extra.iter().any(|field| contains_icase(field, tok))
        })
    }
}

#[must_use]
pub fn contains_icase(haystack: &str, lower_needle: &str) -> bool {
    if lower_needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && lower_needle.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = lower_needle.as_bytes();
        return hb
            .windows(nb.len())
            .any(|window| window.eq_ignore_ascii_case(nb));
    }
    haystack.to_lowercase().contains(lower_needle)
}

fn lowercase_token(token: &str) -> String {
    if token.is_ascii() {
        token.to_ascii_lowercase()
    } else {
        token.to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_whitespace_query_matches_everything() {
        let empty = SearchQuery::parse("   \t\n ");
        assert!(empty.is_empty());
        assert!(empty.matches_text("anything"));
        assert!(empty.matches_fields(&[]));
    }

    #[test]
    fn tokens_match_independently_across_fields_and_order() {
        let q = SearchQuery::parse("Sound   TEST");
        assert_eq!(q.tokens(), &["sound", "test"]);
        assert!(q.matches_fields(&["Test Output", "Play a brief test sound."]));
        assert!(q.matches_text("Test Sound"));
        assert!(!q.matches_fields(&["Default Output", "Play a chime."]));
    }

    #[test]
    fn meta_matches_label_description_aliases_and_extra() {
        let meta = SearchMeta::new(
            "extensions-window-layouts",
            "Window Layouts",
            "Select the active workspace tiling algorithm.",
            "Window layout master dwindle",
        );
        assert!(meta.matches(&SearchQuery::parse("tiling")));
        assert!(meta.matches(&SearchQuery::parse("Window layout")));
        assert!(meta.matches(&SearchQuery::parse("layout window")));
        assert!(!meta.matches(&SearchQuery::parse("scrolling")));
        assert!(meta.matches_with(&SearchQuery::parse("scrolling"), &["Scrolling"]));
    }

    #[test]
    fn unicode_case_insensitive_matching_works() {
        assert!(contains_icase("Café Theme", "café"));
        assert!(SearchQuery::parse("CAFÉ theme").matches_text("Café Theme"));
    }
}

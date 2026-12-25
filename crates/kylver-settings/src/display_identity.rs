// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_protocol::ipc::OutputSummary;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayIdentity {
    pub number: usize,
    pub connector: String,
    pub base_name: String,
    pub disambiguator: Option<String>,
    pub name: String,
    pub numbered_name: String,
    pub full_label: String,
    pub short_label: String,
}

impl DisplayIdentity {
    #[must_use]
    pub fn label_with_status(&self, output: &OutputSummary, is_primary: bool) -> String {
        let mut tags = Vec::new();
        if is_primary {
            tags.push("Primary");
        }
        if !output.enabled {
            tags.push("Disabled");
        }
        if tags.is_empty() {
            self.full_label.clone()
        } else {
            format!("{} ({})", self.full_label, tags.join(", "))
        }
    }

    fn matches_connector(&self, lower_tok: &str) -> bool {
        if lower_tok.is_empty() {
            return true;
        }
        let haystack = self.connector.to_lowercase();
        let mut start = 0;
        while let Some(offset) = haystack[start..].find(lower_tok) {
            let idx = start + offset;
            let at_boundary = haystack[..idx]
                .chars()
                .next_back()
                .is_none_or(|ch| !ch.is_alphanumeric());
            if at_boundary {
                return true;
            }
            let step = haystack[idx..].chars().next().map_or(1, char::len_utf8);
            start = idx + step;
        }
        false
    }
}

fn normalized_base_name(output: &OutputSummary) -> String {
    if output.internal {
        return "Built-in display".to_owned();
    }
    external_base_name(output)
}

fn external_base_name(output: &OutputSummary) -> String {
    let make = output.make.trim();
    let model = output.model.trim();
    if let Some(combined) = combine_make_model(make, model) {
        return combined;
    }
    let stripped = strip_connector_suffix(output.description.trim(), output.name.trim());
    if !stripped.is_empty() {
        return stripped.to_owned();
    }
    if !make.is_empty() {
        return make.to_owned();
    }
    output.name.clone()
}

fn model_includes_make(make: &str, model: &str) -> bool {
    model.eq_ignore_ascii_case(make)
        || model
            .to_ascii_lowercase()
            .starts_with(&make.to_ascii_lowercase())
}

fn combine_make_model(make: &str, model: &str) -> Option<String> {
    if model.is_empty() {
        return None;
    }
    if make.is_empty() || model_includes_make(make, model) {
        return Some(model.to_owned());
    }
    Some(format!("{make} {model}"))
}

fn strip_connector_suffix<'a>(description: &'a str, connector: &str) -> &'a str {
    let suffix = format!("({connector})");
    description
        .strip_suffix(&suffix)
        .map_or(description, str::trim_end)
}

fn short_serial(serial: &str) -> String {
    const MAX_LEN: usize = 12;
    let trimmed = serial.trim();
    let char_count = trimmed.chars().count();
    if char_count <= MAX_LEN {
        trimmed.to_owned()
    } else {
        trimmed
            .chars()
            .skip(char_count - MAX_LEN)
            .collect::<String>()
    }
}

fn group_disambiguators(outputs: &[OutputSummary], indices: &[usize]) -> Vec<Option<String>> {
    if indices.len() <= 1 {
        return vec![None; indices.len()];
    }
    let serials: Vec<&str> = indices
        .iter()
        .map(|&idx| outputs[idx].serial.trim())
        .collect();
    let all_non_empty = serials.iter().all(|s| !s.is_empty());
    if all_non_empty {
        let short_serials: Vec<String> = serials.iter().map(|s| short_serial(s)).collect();
        let unique_short = short_serials
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == indices.len();
        if unique_short {
            return short_serials
                .into_iter()
                .map(|s| Some(format!("S/N {s}")))
                .collect();
        }
        let unique_full = serials
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == indices.len();
        if unique_full {
            return serials
                .into_iter()
                .map(|s| Some(format!("S/N {s}")))
                .collect();
        }
    }
    (1..=indices.len()).map(|n| Some(format!("#{n}"))).collect()
}

#[must_use]
pub fn display_identities(outputs: &[OutputSummary]) -> Vec<DisplayIdentity> {
    let base_names: Vec<String> = outputs.iter().map(normalized_base_name).collect();
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, base) in base_names.iter().enumerate() {
        groups
            .entry(base.trim().to_ascii_lowercase())
            .or_default()
            .push(idx);
    }

    let mut disambiguators: Vec<Option<String>> = vec![None; outputs.len()];
    for indices in groups.values() {
        let suffixes = group_disambiguators(outputs, indices);
        for (&idx, suffix) in indices.iter().zip(suffixes) {
            disambiguators[idx] = suffix;
        }
    }

    outputs
        .iter()
        .enumerate()
        .map(|(idx, output)| {
            let number = idx + 1;
            let base_name = base_names[idx].clone();
            let disambiguator = disambiguators[idx].clone();
            let name = match &disambiguator {
                Some(suffix) => format!("{base_name} ({suffix})"),
                None => base_name.clone(),
            };
            let numbered_name = format!("{number} \u{00B7} {name}");
            let full_label = format!("{numbered_name} \u{00B7} {}", output.name);
            let short_label = match &disambiguator {
                Some(suffix) => format!("{number} \u{00B7} {} ({suffix})", output.name),
                None => format!("{number} \u{00B7} {}", output.name),
            };
            DisplayIdentity {
                number,
                connector: output.name.clone(),
                base_name,
                disambiguator,
                name,
                numbered_name,
                full_label,
                short_label,
            }
        })
        .collect()
}

#[must_use]
pub fn display_identity_for(outputs: &[OutputSummary], connector: &str) -> Option<DisplayIdentity> {
    display_identities(outputs)
        .into_iter()
        .find(|id| id.connector == connector)
}

#[must_use]
pub fn format_display_label(outputs: &[OutputSummary], connector: &str) -> String {
    display_identity_for(outputs, connector)
        .map_or_else(|| connector.to_owned(), |id| id.full_label)
}

#[must_use]
pub fn output_matches_query(
    output: &OutputSummary,
    identity: &DisplayIdentity,
    query: &crate::search::SearchQuery,
) -> bool {
    let description = strip_connector_suffix(output.description.trim(), output.name.trim());
    let text_fields = [
        output.make.as_str(),
        output.model.as_str(),
        output.serial.as_str(),
        description,
        identity.name.as_str(),
        identity.numbered_name.as_str(),
    ];
    query.matches_any(|tok| {
        identity.matches_connector(tok)
            || text_fields
                .iter()
                .any(|field| crate::search::contains_icase(field, tok))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(name: &str, internal: bool, make_model: (&str, &str), serial: &str) -> OutputSummary {
        let (make, model) = make_model;
        OutputSummary {
            name: name.to_owned(),
            internal,
            make: make.to_owned(),
            model: model.to_owned(),
            serial: serial.to_owned(),
            description: format!("{make} {model}"),
            ..OutputSummary::default()
        }
    }

    #[test]
    fn numbers_and_names_distinct_outputs() {
        let outputs = vec![
            out("eDP-1", true, ("BOE", "NE140QDM-NX1"), "EDP-1"),
            out("DP-1", false, ("LG Electronics", "27GN950"), "LG-0042"),
        ];
        let ids = display_identities(&outputs);
        assert_eq!(
            ids[0].full_label,
            "1 \u{00B7} Built-in display \u{00B7} eDP-1"
        );
        assert_eq!(
            ids[1].full_label,
            "2 \u{00B7} LG Electronics 27GN950 \u{00B7} DP-1"
        );
        assert_eq!(ids[0].disambiguator, None);
        assert_eq!(ids[1].disambiguator, None);
    }

    #[test]
    fn adds_distinguishing_suffix_for_identical_models_with_and_without_serials() {
        let with_serials = vec![
            out("DP-1", false, ("LG Electronics", "27GN950"), "LG-0001"),
            out("DP-2", false, ("LG Electronics", "27GN950"), "LG-0002"),
        ];
        let ids = display_identities(&with_serials);
        assert_eq!(ids[0].disambiguator.as_deref(), Some("S/N LG-0001"));
        assert_eq!(ids[1].disambiguator.as_deref(), Some("S/N LG-0002"));
        assert_ne!(ids[0].name, ids[1].name);
        assert!(ids[0].full_label.contains("DP-1"));
        assert!(ids[1].full_label.contains("DP-2"));

        let without_serials = vec![
            out("DP-1", false, ("LG Electronics", "27GN950"), ""),
            out("DP-2", false, ("LG Electronics", "27GN950"), ""),
        ];
        let ids_fallback = display_identities(&without_serials);
        assert_eq!(ids_fallback[0].disambiguator.as_deref(), Some("#1"));
        assert_eq!(ids_fallback[1].disambiguator.as_deref(), Some("#2"));
        assert_ne!(ids_fallback[0].full_label, ids_fallback[1].full_label);
    }

    #[test]
    fn strips_trailing_connector_and_deduplicates_make_prefix() {
        let outputs = vec![
            OutputSummary {
                name: "HDMI-A-1".to_owned(),
                description: "Dell U2723QE (HDMI-A-1)".to_owned(),
                ..OutputSummary::default()
            },
            out("DP-3", false, ("Dell", "Dell U2723QE"), "S1"),
        ];
        let ids = display_identities(&outputs);
        assert_eq!(ids[0].base_name, "Dell U2723QE");
        assert_eq!(ids[1].base_name, "Dell U2723QE");
        assert_eq!(ids[0].disambiguator.as_deref(), Some("#1"));
        assert_eq!(ids[1].disambiguator.as_deref(), Some("#2"));
    }

    #[test]
    fn long_serials_with_shared_suffix_fall_back_to_full_serial() {
        let outputs = vec![
            out("DP-1", false, ("LG", "27GN950"), "AAAA-BBBB-0000-1234"),
            out("DP-2", false, ("LG", "27GN950"), "CCCC-BBBB-0000-1234"),
        ];
        let ids = display_identities(&outputs);
        assert_eq!(
            ids[0].disambiguator.as_deref(),
            Some("S/N AAAA-BBBB-0000-1234")
        );
        assert_eq!(
            ids[1].disambiguator.as_deref(),
            Some("S/N CCCC-BBBB-0000-1234")
        );
    }

    #[test]
    fn connector_query_does_not_match_substring_inside_other_connector() {
        let mut edp = out("eDP-1", true, ("BOE", "NE140QDM-NX1"), "EDP-0001");
        edp.description = "BOE Built-in 14\" Display (eDP-1)".to_owned();
        let dp = out("DP-1", false, ("LG Electronics", "27GN950"), "LG-950-0042");
        let outputs = vec![edp, dp];
        let ids = display_identities(&outputs);

        let dp1_query = crate::search::SearchQuery::parse("DP-1");
        assert!(!output_matches_query(&outputs[0], &ids[0], &dp1_query));
        assert!(output_matches_query(&outputs[1], &ids[1], &dp1_query));

        let edp_query = crate::search::SearchQuery::parse("edp");
        assert!(output_matches_query(&outputs[0], &ids[0], &edp_query));
        assert!(!output_matches_query(&outputs[1], &ids[1], &edp_query));

        let model_suffix = crate::search::SearchQuery::parse("950");
        assert!(output_matches_query(&outputs[1], &ids[1], &model_suffix));

        let full_query = crate::search::SearchQuery::parse("2 \u{00B7} LG 27GN950 \u{00B7} DP-1");
        assert!(output_matches_query(&outputs[1], &ids[1], &full_query));
    }
}

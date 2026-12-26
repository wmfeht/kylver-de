// SPDX-License-Identifier: MIT

#[derive(Clone, Copy)]
struct ByteRange {
    start: usize,
    end: usize,
}

impl ByteRange {
    fn from_tuple((start, end): (usize, usize)) -> Self {
        Self { start, end }
    }

    fn shift_in(self, haystack: &str, offset: usize) -> Option<(usize, usize)> {
        let ns = offset.checked_add(self.start)?;
        let ne = offset.checked_add(self.end)?;
        (ns < ne
            && ne <= haystack.len()
            && haystack.is_char_boundary(ns)
            && haystack.is_char_boundary(ne))
        .then_some((ns, ne))
    }

    fn slice(self, text: &str) -> &str {
        &text[self.start..self.end]
    }
}

#[derive(Clone, Copy)]
struct Haystack<'a>(&'a str);

impl<'a> Haystack<'a> {
    fn shift_ranges(self, offset: usize, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        ranges
            .iter()
            .filter_map(|&range| ByteRange::from_tuple(range).shift_in(self.0, offset))
            .collect()
    }

    fn is_word_boundary(self, span: ByteRange) -> bool {
        let prev_ok = self.0[..span.start]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_alphanumeric());
        let next_ok = self.0[span.end..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_alphanumeric());
        prev_ok && next_ok
    }

    fn find_word_ci(self, needle: &str) -> Option<ByteRange> {
        let needle_lower = needle.to_lowercase();
        if needle_lower.is_empty() {
            return None;
        }
        self.0.char_indices().find_map(|(start, _)| {
            let len = prefix_match_byte_len(Haystack(&self.0[start..]), &needle_lower)?;
            let span = ByteRange {
                start,
                end: start + len,
            };
            self.is_word_boundary(span).then_some(span)
        })
    }
}

fn prefix_match_byte_len(slice: Haystack<'_>, needle_lower: &str) -> Option<usize> {
    let mut byte_len = 0;
    let mut matched = String::with_capacity(needle_lower.len());
    for ch in slice.0.chars() {
        matched.extend(ch.to_lowercase());
        byte_len += ch.len_utf8();
        if matched.len() >= needle_lower.len() {
            return (matched == needle_lower).then_some(byte_len);
        }
    }
    None
}

struct DetailContext<'a> {
    row_detail: Haystack<'a>,
    item_detail: &'a str,
    ranges: &'a [(usize, usize)],
}

struct Segment<'a> {
    text: &'a str,
    span: ByteRange,
}

impl<'a> Segment<'a> {
    fn local_ranges(&self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        ranges
            .iter()
            .filter(|&&(s, e)| s >= self.span.start && e <= self.span.end && s < e)
            .map(|&(s, e)| (s - self.span.start, e - self.span.start))
            .collect()
    }

    fn matched_query(&self, seg_ranges: &[(usize, usize)]) -> String {
        seg_ranges
            .iter()
            .filter(|&&(s, e)| {
                s < e
                    && e <= self.text.len()
                    && self.text.is_char_boundary(s)
                    && self.text.is_char_boundary(e)
            })
            .map(|&(s, e)| &self.text[s..e])
            .collect()
    }

    fn remap_onto(
        &self,
        row_detail: Haystack<'_>,
        target_span: ByteRange,
        seg_ranges: &[(usize, usize)],
    ) -> Vec<(usize, usize)> {
        let target = target_span.slice(row_detail.0);
        if self.text.len() == target.len() && self.text.eq_ignore_ascii_case(target) {
            return row_detail.shift_ranges(target_span.start, seg_ranges);
        }
        let matched = self.matched_query(seg_ranges);
        kylver_services::launcher::fzf_score(&matched, target)
            .map(|m| row_detail.shift_ranges(target_span.start, &m.byte_ranges(target)))
            .unwrap_or_default()
    }
}

impl DetailContext<'_> {
    fn map_segments(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut seg_start = 0;
        for part in self.item_detail.split(" · ") {
            let seg_end = seg_start + part.len();
            let segment = Segment {
                text: part,
                span: ByteRange {
                    start: seg_start,
                    end: seg_end,
                },
            };
            let seg_ranges = segment.local_ranges(self.ranges);
            if !seg_ranges.is_empty()
                && let Some(target_span) = self.row_detail.find_word_ci(segment.text)
            {
                out.extend(segment.remap_onto(self.row_detail, target_span, &seg_ranges));
            }
            seg_start = seg_end + " · ".len();
        }
        out
    }

    fn resolve(&self) -> Vec<(usize, usize)> {
        if self.ranges.is_empty() || self.row_detail.0.is_empty() {
            return Vec::new();
        }
        if self.row_detail.0 == self.item_detail {
            return self.ranges.to_vec();
        }
        if !self.item_detail.is_empty()
            && let Some(offset) = self.row_detail.0.find(self.item_detail)
        {
            return self.row_detail.shift_ranges(offset, self.ranges);
        }
        self.map_segments()
    }
}

pub(crate) fn map_detail_match_ranges(
    row_detail: &str,
    item_detail: &str,
    ranges: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    DetailContext {
        row_detail: Haystack(row_detail),
        item_detail,
        ranges,
    }
    .resolve()
}

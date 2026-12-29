// SPDX-License-Identifier: MIT

use std::{cmp::Reverse, collections::BinaryHeap, sync::Arc};

use super::{
    SearchItem,
    path_match::{Frecency, PathMatcher, PathQuery, rank},
};

pub(super) const PARALLEL_SCORE_THRESHOLD: usize = 50_000;
const MAX_PARALLEL_WORKERS: usize = 4;

#[derive(Clone)]
pub(super) struct SearchScorer {
    frecency: Arc<Frecency>,
}

impl SearchScorer {
    pub(super) fn paths(frecency: Arc<Frecency>) -> Self {
        Self { frecency }
    }

    pub(super) fn prepare(&self, normalized_query: &str) -> PathScorer<'_> {
        PathScorer {
            matcher: PathMatcher::new(&PathQuery::parse(normalized_query)),
            frecency: &self.frecency,
        }
    }
}

pub(super) struct PathScorer<'a> {
    matcher: PathMatcher,
    frecency: &'a Frecency,
}

impl PathScorer<'_> {
    pub(super) fn score(&mut self, item: &SearchItem) -> Option<i64> {
        let text = item.path_score(&mut self.matcher)?;
        Some(rank(
            text,
            self.frecency.bias(&item.path, item.is_directory),
        ))
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Ranked<'a> {
    score: i64,
    tie: Reverse<(&'a str, &'a str, usize)>,
}

impl<'a> Ranked<'a> {
    fn new(score: i64, item: &'a SearchItem, position: usize) -> Self {
        Self {
            score,
            tie: Reverse((item.search_name(), item.search_path(), position)),
        }
    }

    fn position(&self) -> usize {
        self.tie.0.2
    }
}

type RankedPosition<'a> = Reverse<Ranked<'a>>;

#[derive(Clone, Copy)]
struct Ranking<'a> {
    normalized_query: &'a str,
    scorer: &'a SearchScorer,
    limit: usize,
}

fn score_in_parallel<'a>(
    index: &'a [SearchItem],
    ranking: Ranking<'_>,
    worker_count: usize,
) -> BinaryHeap<RankedPosition<'a>> {
    let chunk_size = index.len().div_ceil(worker_count);
    std::thread::scope(|scope| {
        let workers = index
            .chunks(chunk_size)
            .enumerate()
            .map(|(chunk, items)| {
                scope.spawn(move || score_range(items, chunk * chunk_size, ranking))
            })
            .collect::<Vec<_>>();
        let mut best = BinaryHeap::with_capacity(ranking.limit + 1);
        for worker in workers {
            let candidates = match worker.join() {
                Ok(candidates) => candidates,
                Err(payload) => std::panic::resume_unwind(payload),
            };
            for Reverse(candidate) in candidates {
                retain_candidate(&mut best, candidate, ranking.limit);
            }
        }
        best
    })
}

pub(super) fn score_index_with_limit(
    index: &[SearchItem],
    normalized_query: &str,
    scorer: &SearchScorer,
    limit: usize,
) -> Vec<(i64, SearchItem)> {
    if limit == 0 || index.is_empty() {
        return Vec::new();
    }
    let ranking = Ranking {
        normalized_query,
        scorer,
        limit,
    };
    let worker_count = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_PARALLEL_WORKERS);
    let best = if index.len() < PARALLEL_SCORE_THRESHOLD || worker_count == 1 {
        score_range(index, 0, ranking)
    } else {
        score_in_parallel(index, ranking, worker_count)
    };
    best.into_sorted_vec()
        .into_iter()
        .map(|Reverse(ranked)| (ranked.score, index[ranked.position()].clone()))
        .collect()
}

fn score_range<'a>(
    index: &'a [SearchItem],
    position_offset: usize,
    ranking: Ranking<'_>,
) -> BinaryHeap<RankedPosition<'a>> {
    let mut best = BinaryHeap::with_capacity(ranking.limit + 1);
    let mut scorer = ranking.scorer.prepare(ranking.normalized_query);
    for (position, item) in index.iter().enumerate() {
        let Some(score) = scorer.score(item) else {
            continue;
        };
        retain_candidate(
            &mut best,
            Ranked::new(score, item, position_offset + position),
            ranking.limit,
        );
    }
    best
}

fn retain_candidate<'a>(
    best: &mut BinaryHeap<RankedPosition<'a>>,
    candidate: Ranked<'a>,
    limit: usize,
) {
    if best.len() < limit {
        best.push(Reverse(candidate));
    } else if best.peek().is_some_and(|Reverse(worst)| candidate > *worst) {
        best.pop();
        best.push(Reverse(candidate));
    }
}

pub(super) fn insert_match_with_limit(
    matches: &mut Vec<(i64, SearchItem)>,
    score: i64,
    item: &SearchItem,
    limit: usize,
) {
    if limit == 0 {
        return;
    }
    let ranked = Ranked::new(score, item, 0);
    let position =
        matches.partition_point(|(kept_score, kept)| Ranked::new(*kept_score, kept, 0) > ranked);
    if position < limit {
        matches.insert(position, (score, item.clone()));
        matches.truncate(limit);
    }
}

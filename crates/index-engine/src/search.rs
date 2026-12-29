use std::{cell::OnceCell, cmp::Reverse, collections::HashSet, sync::Arc};

use levenshtein_automata::{DFA, Distance};
use tantivy::{
    DocAddress, DocSet, Order, TERMINATED, Term,
    collector::{
        Count, TopDocs,
        sort_key::{SortBySimilarityScore, SortByStaticFastValue, SortByString},
    },
    query::{BooleanQuery, ConstScoreQuery, EnableScoring, Occur, Query},
    schema::Field,
    tokenizer::MAX_TOKEN_LEN,
};
use terminoxide_core_model::{CodeSystem, Concept};

mod matching;

use super::{
    CODE_KEY_FIELD, INDEXED_PREFIX_CHARS, IndexError, SHORTEST_LABEL_FIELD, SUBTYPE_COUNT_FIELD,
    Scope, SearchFilter, TerminologyEngine, normalize, term_query,
};
pub(super) use matching::{FuzzyCache, SystemFilter};
use matching::{PrefixQuery, ScoredFuzzyQuery};

const MAX_FUZZY_CANDIDATES: usize = 512;
const NARROW_FUZZY_CANDIDATES: usize = 64;
const MIN_TOKENS_FOR_CANDIDATE_FILTER: usize = 4;

impl TerminologyEngine {
    /// Searches an index built with the current format.
    ///
    /// Whole-term matches come before prefixes of a preferred term or designation.
    /// Fuzzy matches follow, ordered by fewer token edits. Ties use the canonical code key.
    pub fn search(&self, text: &str, limit: usize) -> Result<Vec<Concept>, IndexError> {
        self.search_system(text, limit, None)
    }

    /// Runs every stage against an optional code-system filter.
    pub fn search_system(
        &self,
        text: &str,
        limit: usize,
        system: Option<CodeSystem>,
    ) -> Result<Vec<Concept>, IndexError> {
        self.search_filtered(
            text,
            limit,
            SearchFilter {
                system,
                scope: None,
            },
        )
    }

    fn search_filtered(
        &self,
        text: &str,
        limit: usize,
        filter: SearchFilter<'_>,
    ) -> Result<Vec<Concept>, IndexError> {
        let normalized = normalize(text);
        let limit = self.result_limit(limit);
        if normalized.is_empty()
            || limit == 0
            || filter
                .system
                .is_some_and(|system| !self.manifest.contains_system(system))
        {
            return Ok(Vec::new());
        }

        let token_field = self
            .fields
            .term_token
            .ok_or(IndexError::RankedSearchRequiresReindex)?;
        let exact_field = self.fields.exact_term;
        let exact = self.filtered_query(Box::new(term_query(exact_field, &normalized)), filter);
        let mut addresses = self.addresses_by_code(exact.as_ref(), limit)?;
        if addresses.len() == limit {
            return self.resolve_addresses(addresses);
        }

        // Request the full limit in each tier. At most the number of already
        // selected documents can be skipped, so this cannot hide a new result.
        let mut seen: HashSet<_> = addresses.iter().copied().collect();
        let prefix = self.filtered_query(self.prefix_query(&normalized), filter);
        let prefix_hits = if filter.scope.is_some() && self.fields.subtype_count.is_some() {
            self.scoped_ranked_addresses(&ConstScoreQuery::new(prefix, 1.0), limit)?
        } else {
            self.addresses_by_code(prefix.as_ref(), limit)?
        };
        append_distinct(&mut addresses, &mut seen, prefix_hits, limit);
        if addresses.len() == limit {
            return self.resolve_addresses(addresses);
        }

        if addresses.is_empty()
            && filter.scope.is_some()
            && let Some(system) = filter.system
        {
            // A correctly spelled designation from the same terminology may
            // belong to a different subset. Misspelling it into a valid
            // member would suggest a different concept.
            let exact = term_query(exact_field, &normalized);
            if self.searcher.doc_freq(exact.term())? != 0 {
                let query = self.filtered_query(
                    Box::new(exact),
                    SearchFilter {
                        system: Some(system),
                        scope: None,
                    },
                );
                if self.searcher.search(query.as_ref(), &Count)? != 0 {
                    return Ok(Vec::new());
                }
            }
        }

        let query_tokens = query_tokens(&normalized);
        if query_tokens.iter().all(|token| token.max_distance == 0) {
            return self.resolve_addresses(addresses);
        }

        // Prefer a one-edit full designation, then a corrected leading
        // token, when the scope has no literal hit.
        if filter.scope.is_some()
            && let [token] = query_tokens.as_slice()
            && let Some(field) = self.fields.leading_token
            && !self.has_scoped_literal(token_field, token.text, filter)?
        {
            for field in [exact_field, field] {
                let corrected = self.filtered_query(
                    Box::new(ScoredFuzzyQuery::new(
                        field,
                        token.text,
                        1,
                        &self.fuzzy_postings,
                    )),
                    filter,
                );
                let hits = self.scoped_ranked_addresses(corrected.as_ref(), limit)?;
                append_distinct(&mut addresses, &mut seen, hits, limit);
                if addresses.len() == limit {
                    return self.resolve_addresses(addresses);
                }
            }
        }

        // A small candidate set can include the zero-edit tier without a
        // separate intersection of every literal token in a long label.
        if query_tokens.len() >= MIN_TOKENS_FOR_CANDIDATE_FILTER
            && let Some(matches) = self.score_candidates(
                token_field,
                &query_tokens,
                &seen,
                limit - addresses.len(),
                filter,
                NARROW_FUZZY_CANDIDATES,
            )?
        {
            let mut results = self.resolve_addresses(addresses)?;
            results.extend(matches);
            return Ok(results);
        }

        // A document matching every token with zero edits has the maximum fuzzy
        // score. The result order in this tier is the canonical code order.
        let remaining = limit - addresses.len();
        let literal_queries: Vec<_> = query_tokens
            .iter()
            .map(|token| term_query(token_field, token.text))
            .collect();
        let mut enough_literal_matches = true;
        for query in &literal_queries {
            if self.searcher.doc_freq(query.term())? < remaining as u64 {
                enough_literal_matches = false;
                break;
            }
        }
        if enough_literal_matches {
            let literal = BooleanQuery::new(
                literal_queries
                    .into_iter()
                    .map(|query| {
                        let query: Box<dyn Query> = Box::new(query);
                        (Occur::Must, query)
                    })
                    .collect(),
            );
            let literal = self.filtered_query(Box::new(literal), filter);
            append_distinct(
                &mut addresses,
                &mut seen,
                self.addresses_by_code(literal.as_ref(), limit)?,
                limit,
            );
            if addresses.len() == limit {
                return self.resolve_addresses(addresses);
            }
        }

        // For a query without literal hits, try the cheaper one-edit tier before
        // expanding to two edits. Every one-edit hit precedes the two-edit hits.
        if addresses.is_empty()
            && let [token] = query_tokens.as_slice()
            && token.max_distance == 2
        {
            let near = Box::new(ScoredFuzzyQuery::new(
                token_field,
                token.text,
                1,
                &self.fuzzy_postings,
            ));
            append_distinct(
                &mut addresses,
                &mut seen,
                self.fuzzy_addresses(near, limit, filter)?,
                limit,
            );
            if addresses.len() == limit {
                return self.resolve_addresses(addresses);
            }
        }

        if query_tokens.len() >= MIN_TOKENS_FOR_CANDIDATE_FILTER
            && let Some(matches) = self.score_candidates(
                token_field,
                &query_tokens,
                &seen,
                limit - addresses.len(),
                filter,
                MAX_FUZZY_CANDIDATES,
            )?
        {
            let mut results = self.resolve_addresses(addresses)?;
            results.extend(matches);
            return Ok(results);
        }

        let fuzzy = self.fuzzy_query(token_field, &query_tokens);
        append_distinct(
            &mut addresses,
            &mut seen,
            self.fuzzy_addresses(Box::new(fuzzy), limit, filter)?,
            limit,
        );
        self.resolve_addresses(addresses)
    }

    fn prefix_query(&self, normalized: &str) -> Box<dyn Query> {
        match self.fields.short_prefix {
            Some(field) if normalized.chars().nth(INDEXED_PREFIX_CHARS).is_none() => {
                Box::new(term_query(field, normalized))
            }
            _ => Box::new(PrefixQuery::new(self.fields.exact_term, normalized)),
        }
    }

    fn scoped_ranked_addresses(
        &self,
        query: &dyn Query,
        limit: usize,
    ) -> Result<Vec<DocAddress>, IndexError> {
        let score = (SortBySimilarityScore, Order::Desc);
        let length = (
            SortByStaticFastValue::<u64>::for_field(SHORTEST_LABEL_FIELD),
            Order::Asc,
        );
        let code = (SortByString::for_field(CODE_KEY_FIELD), Order::Asc);
        let top = TopDocs::with_limit(limit);
        if self.fields.subtype_count.is_some() {
            let subtypes = (
                SortByStaticFastValue::<u64>::for_field(SUBTYPE_COUNT_FIELD),
                Order::Desc,
            );
            return Ok(self
                .searcher
                .search(query, &top.order_by((score, subtypes, length, code)))?
                .into_iter()
                .map(|(_, address)| address)
                .collect());
        }
        Ok(self
            .searcher
            .search(query, &top.order_by((score, length, code)))?
            .into_iter()
            .map(|(_, address)| address)
            .collect())
    }

    fn has_scoped_literal(
        &self,
        field: Field,
        text: &str,
        filter: SearchFilter<'_>,
    ) -> Result<bool, IndexError> {
        let query = term_query(field, text);
        if self.searcher.doc_freq(query.term())? == 0 {
            return Ok(false);
        }
        let scoped = self.filtered_query(Box::new(query), filter);
        Ok(self.searcher.search(scoped.as_ref(), &Count)? != 0)
    }

    fn fuzzy_query(&self, token_field: Field, tokens: &[QueryToken<'_>]) -> BooleanQuery {
        BooleanQuery::new(
            tokens
                .iter()
                .map(|token| {
                    (
                        Occur::Must,
                        fuzzy_token(token_field, token, &self.fuzzy_postings),
                    )
                })
                .collect(),
        )
    }

    fn fuzzy_addresses(
        &self,
        query: Box<dyn Query>,
        limit: usize,
        filter: SearchFilter<'_>,
    ) -> Result<Vec<DocAddress>, IndexError> {
        let collector = TopDocs::with_limit(limit).order_by((
            (SortBySimilarityScore, Order::Desc),
            (SortByString::for_field(CODE_KEY_FIELD), Order::Asc),
        ));
        let query = self.filtered_query(query, filter);
        Ok(self
            .searcher
            .search(query.as_ref(), &collector)?
            .into_iter()
            .map(|(_, address)| address)
            .collect())
    }

    fn score_candidates(
        &self,
        field: Field,
        tokens: &[QueryToken<'_>],
        seen: &HashSet<DocAddress>,
        limit: usize,
        filter: SearchFilter<'_>,
        max_candidates: usize,
    ) -> Result<Option<Vec<Concept>>, IndexError> {
        // Every fuzzy result must match every token. Literal document frequencies
        // give a cheap estimate of the most selective fuzzy expansions.
        let mut frequencies = Vec::with_capacity(tokens.len());
        for token in tokens {
            let term = Term::from_field_text(field, token.text);
            let frequency = self.searcher.doc_freq(&term)?;
            if frequency == 0 && token.max_distance == 0 {
                return Ok(Some(Vec::new()));
            }
            frequencies.push((frequency, token));
        }
        // Long, rare tokens are usually the most selective after expansion.
        frequencies.sort_unstable_by_key(|&(frequency, token)| {
            (frequency, Reverse(token.text.len()), token.max_distance)
        });
        let mut required: Vec<_> = frequencies
            .iter()
            .filter_map(|&(_, token)| {
                (token.max_distance == 0).then(|| {
                    let query: Box<dyn Query> = Box::new(term_query(field, token.text));
                    (Occur::Must, query)
                })
            })
            .collect();
        let fuzzy: Vec<_> = frequencies
            .iter()
            .filter_map(|&(_, token)| (token.max_distance > 0).then_some(token))
            .collect();
        let (anchors, other_tokens) = fuzzy.split_at(2.min(fuzzy.len()));
        for token in anchors {
            required.push((Occur::Must, fuzzy_token(field, token, &self.fuzzy_postings)));
        }
        let Some(hits) =
            self.collect_candidates(BooleanQuery::new(required), seen, filter, max_candidates)?
        else {
            return Ok(None);
        };
        let scoring_order: Vec<_> = other_tokens.iter().chain(anchors).copied().collect();
        self.rank_candidates(&scoring_order, hits, limit).map(Some)
    }

    fn collect_candidates(
        &self,
        query: BooleanQuery,
        seen: &HashSet<DocAddress>,
        filter: SearchFilter<'_>,
        max_candidates: usize,
    ) -> Result<Option<Vec<DocAddress>>, IndexError> {
        let query = self.filtered_query(Box::new(query), filter);
        let weight = query.weight(EnableScoring::disabled_from_searcher(&self.searcher))?;
        let mut hits = Vec::new();
        for (ordinal, segment) in self.searcher.segment_readers().iter().enumerate() {
            let mut scorer = weight.scorer(segment, 1.0)?;
            while scorer.doc() != TERMINATED {
                let doc = scorer.doc();
                if !segment.is_deleted(doc) {
                    let address = DocAddress::new(ordinal as u32, doc);
                    if !seen.contains(&address) {
                        if hits.len() == max_candidates {
                            // Fall back to the full postings query for broad candidate sets.
                            return Ok(None);
                        }
                        hits.push(address);
                    }
                }
                scorer.advance();
            }
        }
        Ok(Some(hits))
    }

    fn rank_candidates(
        &self,
        tokens: &[&QueryToken<'_>],
        hits: Vec<DocAddress>,
        limit: usize,
    ) -> Result<Vec<Concept>, IndexError> {
        let matchers: Vec<_> = tokens
            .iter()
            .map(|&token| TokenMatcher {
                token,
                automaton: OnceCell::new(),
                cache: &self.fuzzy_postings,
            })
            .collect();
        let mut matches = Vec::new();
        for address in hits {
            let concept = self.concept(address)?;
            let terms: Vec<_> = std::iter::once(concept.display.as_str())
                .chain(concept.designations.iter().map(|term| term.value.as_str()))
                .map(normalize)
                .collect();
            let words: Vec<_> = terms
                .iter()
                .flat_map(|term| self::tokens(term))
                .filter(|word| word.len() <= MAX_TOKEN_LEN)
                .collect();
            let distance: Option<usize> = matchers
                .iter()
                .map(|matcher| matcher.distance(&words).map(usize::from))
                .sum();
            if let Some(distance) = distance {
                matches.push((distance, concept));
            }
        }
        // Each token adds a fixed maximum score minus its best distance.
        matches.sort_unstable_by(|(left_distance, left), (right_distance, right)| {
            left_distance
                .cmp(right_distance)
                .then_with(|| left.system.as_str().cmp(right.system.as_str()))
                .then_with(|| left.code.cmp(&right.code))
        });
        matches.truncate(limit);
        Ok(matches.into_iter().map(|(_, concept)| concept).collect())
    }

    pub(crate) fn scoped_page(
        &self,
        scope: &Scope,
        text: &str,
        offset: usize,
        limit: usize,
        include_total: bool,
    ) -> Result<(Vec<Concept>, Option<usize>), IndexError> {
        let field = self.fields.scope.ok_or(IndexError::SchemaMismatch)?;
        let membership = term_query(field, &scope.id);
        let normalized = normalize(text);
        if normalized.is_empty() {
            let count = self
                .fuzzy_postings
                .scoped_total(&scope.id, "", || self.searcher.search(&membership, &Count))?;
            if offset >= count {
                return Ok((Vec::new(), include_total.then_some(count)));
            }
            let collector = TopDocs::with_limit(limit)
                .and_offset(offset)
                .order_by_string_fast_field(CODE_KEY_FIELD, Order::Asc);
            let addresses = self
                .searcher
                .search(&membership, &collector)?
                .into_iter()
                .map(|(_, address)| address)
                .collect();
            return Ok((
                self.resolve_addresses(addresses)?,
                include_total.then_some(count),
            ));
        }
        let filter = SearchFilter {
            system: Some(scope.system),
            scope: Some(&scope.id),
        };
        let results = self.search_filtered(text, offset + limit, filter)?;
        if results.is_empty() {
            return Ok((results, include_total.then_some(0)));
        }
        let total = if include_total {
            let count = self
                .fuzzy_postings
                .scoped_total(&scope.id, &normalized, || {
                    let mut queries = vec![
                        (
                            Occur::Should,
                            Box::new(term_query(self.fields.exact_term, &normalized))
                                as Box<dyn Query>,
                        ),
                        (Occur::Should, self.prefix_query(&normalized)),
                    ];
                    let tokens = query_tokens(&normalized);
                    if tokens.iter().any(|token| token.max_distance != 0) {
                        let field = self
                            .fields
                            .term_token
                            .ok_or(IndexError::RankedSearchRequiresReindex)?;
                        queries.push((Occur::Should, Box::new(self.fuzzy_query(field, &tokens))));
                        if let [token] = tokens.as_slice()
                            && self.fields.leading_token.is_some()
                            && !self.has_scoped_literal(field, token.text, filter)?
                        {
                            queries.push((
                                Occur::Should,
                                Box::new(ScoredFuzzyQuery::new(
                                    self.fields.exact_term,
                                    token.text,
                                    1,
                                    &self.fuzzy_postings,
                                )),
                            ));
                        }
                    }
                    let union = self.filtered_query(Box::new(BooleanQuery::new(queries)), filter);
                    Ok::<_, IndexError>(self.searcher.search(union.as_ref(), &Count)?)
                })?;
            Some(count)
        } else {
            None
        };
        Ok((results.into_iter().skip(offset).collect(), total))
    }

    pub(crate) fn scope_contains(
        &self,
        scope: &str,
        system: CodeSystem,
        code: &str,
    ) -> Result<bool, IndexError> {
        let query = term_query(self.fields.code_key, &super::code_key(system, code));
        let query = self.filtered_query(
            Box::new(query),
            SearchFilter {
                system: None,
                scope: Some(scope),
            },
        );
        Ok(self.searcher.search(query.as_ref(), &Count)? != 0)
    }
}

fn append_distinct(
    addresses: &mut Vec<DocAddress>,
    seen: &mut HashSet<DocAddress>,
    hits: Vec<DocAddress>,
    limit: usize,
) {
    let remaining = limit - addresses.len();
    addresses.extend(
        hits.into_iter()
            .filter(|address| seen.insert(*address))
            .take(remaining),
    );
}

pub(super) fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
}

struct QueryToken<'a> {
    text: &'a str,
    max_distance: u8,
}

fn query_tokens(text: &str) -> Vec<QueryToken<'_>> {
    let mut query_tokens: Vec<QueryToken<'_>> = Vec::new();
    for token in tokens(text) {
        if query_tokens.iter().any(|entry| entry.text == token) {
            continue;
        }
        let max_distance = match token.chars().take(7).count() {
            0..=3 => 0,
            4..=6 => 1,
            _ => 2,
        };
        query_tokens.push(QueryToken {
            text: token,
            max_distance,
        });
    }
    query_tokens
}

struct TokenMatcher<'a> {
    token: &'a QueryToken<'a>,
    automaton: OnceCell<Arc<DFA>>,
    cache: &'a FuzzyCache,
}

impl TokenMatcher<'_> {
    fn distance(&self, words: &[&str]) -> Option<u8> {
        if words.contains(&self.token.text) {
            return Some(0);
        }
        let automaton = self.automaton.get_or_init(|| {
            self.cache
                .automaton(self.token.text, self.token.max_distance)
        });
        let mut best = None;
        let text = self.token.text;
        for &word in words {
            if text.len().abs_diff(word.len()) > usize::from(self.token.max_distance)
                && text.is_ascii()
                && word.is_ascii()
            {
                continue;
            }
            match automaton.eval(word) {
                // Literal matches were already checked, so one is optimal here.
                Distance::Exact(1) => return Some(1),
                Distance::Exact(distance) => best = Some(distance),
                Distance::AtLeast(_) => {}
            }
        }
        best
    }
}

fn fuzzy_token(field: Field, token: &QueryToken<'_>, cache: &Arc<FuzzyCache>) -> Box<dyn Query> {
    if token.max_distance == 0 {
        Box::new(ConstScoreQuery::new(
            Box::new(term_query(field, token.text)),
            1.0,
        ))
    } else {
        Box::new(ScoredFuzzyQuery::new(
            field,
            token.text,
            token.max_distance,
            cache,
        ))
    }
}

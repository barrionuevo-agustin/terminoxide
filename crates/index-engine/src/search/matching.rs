use std::{
    fmt,
    hash::{BuildHasher, RandomState},
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use arc_swap::ArcSwapOption;
use levenshtein_automata::{DFA, Distance, LevenshteinAutomatonBuilder, SINK_STATE};
use tantivy::{
    DocId, DocSet, InvertedIndexReader, Score, SegmentReader, TERMINATED, TantivyError,
    index::SegmentId,
    postings::{BlockSegmentPostings, SegmentPostings, TermInfo},
    query::{
        BitSetDocSet, ConstScorer, EmptyScorer, EnableScoring, Explanation, Query, Scorer, Weight,
    },
    schema::{Field, IndexRecordOption},
};
use tantivy_common::BitSet;
use tantivy_fst::Automaton;

fn build_automaton(text: &str, distance: u8) -> DFA {
    static ONE_EDIT: LazyLock<LevenshteinAutomatonBuilder> =
        LazyLock::new(|| LevenshteinAutomatonBuilder::new(1, true));
    static TWO_EDITS: LazyLock<LevenshteinAutomatonBuilder> =
        LazyLock::new(|| LevenshteinAutomatonBuilder::new(2, true));

    match distance {
        1 => ONE_EDIT.build_dfa(text),
        2 => TWO_EDITS.build_dfa(text),
        _ => unreachable!("fuzzy tokens allow one or two edits"),
    }
}

#[derive(Debug, Clone)]
pub(super) struct PrefixQuery {
    field: Field,
    bytes: Vec<u8>,
}

impl PrefixQuery {
    pub(super) fn new(field: Field, prefix: &str) -> Self {
        Self {
            field,
            bytes: prefix.as_bytes().to_vec(),
        }
    }
}

impl Query for PrefixQuery {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(self.clone()))
    }
}

impl Weight for PrefixQuery {
    fn scorer(&self, segment: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let index = segment.inverted_index(self.field)?;
        let mut end = self.bytes.clone();
        // A nonempty UTF-8 string never ends with 0xff.
        *end.last_mut().expect("nonempty prefix") += 1;
        let mut terms = index
            .terms()
            .range()
            .ge(&self.bytes)
            .lt(&end)
            .into_stream()?;
        let mut hits = BitSet::with_max_value(segment.max_doc());
        let mut postings = None;
        while let Some((_, info)) = terms.next() {
            for_each_posting_block(&index, info, &mut postings, |docs| {
                for &doc in docs {
                    hits.insert(doc);
                }
            })?;
        }
        Ok(Box::new(ConstScorer::new(BitSetDocSet::from(hits), boost)))
    }

    fn explain(&self, segment: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.scorer(segment, 1.0)?;
        if scorer.doc() <= doc && scorer.seek(doc) == doc {
            Ok(Explanation::new(
                "Term starts with the prefix",
                scorer.score(),
            ))
        } else {
            Err(TantivyError::InvalidArgument(
                "Document does not match the prefix".into(),
            ))
        }
    }
}

#[derive(Debug)]
pub(crate) struct SystemFilter {
    pub(crate) query: Box<dyn Query>,
    pub(crate) system: tantivy::Term,
}

impl Clone for SystemFilter {
    fn clone(&self) -> Self {
        Self {
            query: self.query.box_clone(),
            system: self.system.clone(),
        }
    }
}

impl Query for SystemFilter {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(SystemWeight {
            query: self.query.weight(scoring)?,
            system: self.system.clone(),
        }))
    }
}

struct SystemWeight {
    query: Box<dyn Weight>,
    system: tantivy::Term,
}

impl Weight for SystemWeight {
    fn scorer(&self, segment: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let index = segment.inverted_index(self.system.field())?;
        let Some(info) = index.get_term_info(&self.system)? else {
            return Ok(Box::new(EmptyScorer));
        };
        let query = self.query.scorer(segment, boost)?;
        if info.doc_freq == segment.max_doc() {
            return Ok(query);
        }
        let filter = index.read_postings_from_terminfo(&info, IndexRecordOption::Basic)?;
        let mut scorer = SystemScorer {
            query,
            filter,
            doc: TERMINATED,
        };
        scorer.align(scorer.query.doc());
        Ok(Box::new(scorer))
    }

    fn explain(&self, segment: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.scorer(segment, 1.0)?;
        if scorer.doc() <= doc && scorer.seek(doc) == doc {
            self.query.explain(segment, doc)
        } else {
            Err(TantivyError::InvalidArgument(
                "Document does not match the filtered query".into(),
            ))
        }
    }
}

struct SystemScorer {
    query: Box<dyn Scorer>,
    filter: SegmentPostings,
    doc: DocId,
}

impl SystemScorer {
    fn align(&mut self, mut doc: DocId) -> DocId {
        while doc != TERMINATED {
            let mut allowed = self.filter.doc();
            if allowed < doc {
                allowed = self.filter.seek(doc);
            }
            if allowed == doc {
                self.doc = doc;
                return doc;
            }
            if allowed == TERMINATED {
                break;
            }
            // Advance the inner conjunction across small gaps to keep its
            // current cursors. A seek skips a long run outside this system.
            doc = if allowed - doc > 128 {
                self.query.seek(allowed)
            } else {
                self.query.advance()
            };
        }
        self.doc = TERMINATED;
        TERMINATED
    }
}

impl DocSet for SystemScorer {
    fn doc(&self) -> DocId {
        self.doc
    }

    fn advance(&mut self) -> DocId {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let doc = self.query.advance();
        self.align(doc)
    }

    fn seek(&mut self, target: DocId) -> DocId {
        if self.doc >= target {
            return self.doc;
        }
        let doc = self.query.seek(target);
        self.align(doc)
    }

    fn size_hint(&self) -> u32 {
        self.query.size_hint().min(self.filter.size_hint())
    }
}

impl Scorer for SystemScorer {
    fn score(&mut self) -> Score {
        self.query.score()
    }
}

fn for_each_posting_block(
    index: &InvertedIndexReader,
    info: &TermInfo,
    scratch: &mut Option<BlockSegmentPostings>,
    mut collect: impl FnMut(&[DocId]),
) -> tantivy::Result<()> {
    let postings = match scratch {
        Some(postings) => {
            index.reset_block_postings_from_terminfo(info, postings)?;
            postings
        }
        None => {
            scratch.insert(index.read_block_postings_from_terminfo(info, IndexRecordOption::Basic)?)
        }
    };
    while !postings.docs().is_empty() {
        collect(postings.docs());
        postings.advance();
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(super) struct ScoredFuzzyQuery {
    field: Field,
    text: Arc<str>,
    distance: u8,
    cache: Arc<FuzzyCache>,
}

impl ScoredFuzzyQuery {
    pub(super) fn new(field: Field, text: &str, distance: u8, cache: &Arc<FuzzyCache>) -> Self {
        Self {
            field,
            text: Arc::from(text),
            distance,
            cache: Arc::clone(cache),
        }
    }
}

impl Query for ScoredFuzzyQuery {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(FuzzyWeight {
            query: self.clone(),
            automaton: OnceLock::new(),
            scored: scoring.is_scoring_enabled(),
        }))
    }
}

// Three one-bit-per-document sets per slot yield at most 24 MB of retained
// bit sets, even if every key lands on a different segment at the size cap.
const POSTINGS_CACHE_SETS: usize = 16;
const CACHE_WAYS: usize = 4;
const MAX_CACHE_SEGMENT_DOCS: u32 = 1_000_000;
const MAX_CACHE_TOKEN_BYTES: usize = 64;
const AUTOMATA_CACHE_SETS: usize = 8;
const MAX_CACHE_AUTOMATON_STATES: usize = 256;

struct CacheSet<T> {
    ways: [ArcSwapOption<T>; CACHE_WAYS],
    next: AtomicUsize,
}

impl<T> Default for CacheSet<T> {
    fn default() -> Self {
        Self {
            ways: std::array::from_fn(|_| ArcSwapOption::empty()),
            next: AtomicUsize::new(0),
        }
    }
}

impl<T> CacheSet<T> {
    fn find(&self, mut matches: impl FnMut(&T) -> bool) -> Option<Arc<T>> {
        for way in &self.ways {
            let entry = way.load();
            if let Some(value) = entry.as_ref()
                && matches(value)
            {
                return Some(Arc::clone(value));
            }
        }
        None
    }

    fn insert(&self, entry: Arc<T>) {
        let way = self.next.fetch_add(1, Ordering::Relaxed) % CACHE_WAYS;
        self.ways[way].store(Some(entry));
    }
}

pub(crate) struct FuzzyCache {
    hasher: RandomState,
    postings: [CacheSet<FuzzyPostings>; POSTINGS_CACHE_SETS],
    automata: [CacheSet<CachedAutomaton>; AUTOMATA_CACHE_SETS],
    totals: [CacheSet<ScopedTotal>; AUTOMATA_CACHE_SETS],
}

impl Default for FuzzyCache {
    fn default() -> Self {
        Self {
            hasher: RandomState::new(),
            postings: std::array::from_fn(|_| CacheSet::default()),
            automata: std::array::from_fn(|_| CacheSet::default()),
            totals: std::array::from_fn(|_| CacheSet::default()),
        }
    }
}

impl fmt::Debug for FuzzyCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuzzyCache").finish_non_exhaustive()
    }
}

struct CachedAutomaton {
    text: Box<str>,
    distance: u8,
    automaton: Arc<DFA>,
}

struct ScopedTotal {
    scope: Box<str>,
    text: Box<str>,
    total: usize,
}

impl FuzzyCache {
    pub(super) fn scoped_total<E>(
        &self,
        scope: &str,
        text: &str,
        count: impl FnOnce() -> Result<usize, E>,
    ) -> Result<usize, E> {
        if text.len() > MAX_CACHE_TOKEN_BYTES {
            return count();
        }
        let set = &self.totals[self.hasher.hash_one((scope, text)) as usize % self.totals.len()];
        if let Some(entry) =
            set.find(|entry| entry.scope.as_ref() == scope && entry.text.as_ref() == text)
        {
            return Ok(entry.total);
        }
        let total = count()?;
        set.insert(Arc::new(ScopedTotal {
            scope: scope.into(),
            text: text.into(),
            total,
        }));
        Ok(total)
    }

    pub(super) fn automaton(&self, text: &str, distance: u8) -> Arc<DFA> {
        if text.len() > MAX_CACHE_TOKEN_BYTES {
            return Arc::new(build_automaton(text, distance));
        }
        let set =
            &self.automata[self.hasher.hash_one((text, distance)) as usize % AUTOMATA_CACHE_SETS];
        if let Some(entry) =
            set.find(|entry| entry.text.as_ref() == text && entry.distance == distance)
        {
            return Arc::clone(&entry.automaton);
        }
        let automaton = Arc::new(build_automaton(text, distance));
        if automaton.num_states() <= MAX_CACHE_AUTOMATON_STATES {
            set.insert(Arc::new(CachedAutomaton {
                text: text.into(),
                distance,
                automaton: Arc::clone(&automaton),
            }));
        }
        automaton
    }
}

#[derive(PartialEq, Eq, Hash)]
struct PostingsKey {
    segment: SegmentId,
    field: Field,
    text: Arc<str>,
    distance: u8,
}

struct FuzzyPostings {
    key: PostingsKey,
    matches: BitSet,
    exact: Option<BitSet>,
    one_edit: Option<BitSet>,
}

struct EditAutomaton(Arc<DFA>);

impl Automaton for EditAutomaton {
    type State = u32;

    fn start(&self) -> Self::State {
        self.0.initial_state()
    }

    fn is_match(&self, state: &Self::State) -> bool {
        matches!(self.0.distance(*state), Distance::Exact(_))
    }

    fn can_match(&self, state: &Self::State) -> bool {
        *state != SINK_STATE
    }

    fn accept(&self, state: &Self::State, byte: u8) -> Self::State {
        self.0.transition(*state, byte)
    }
}

struct FuzzyWeight {
    query: ScoredFuzzyQuery,
    automaton: OnceLock<EditAutomaton>,
    scored: bool,
}

impl FuzzyWeight {
    fn postings(&self, segment: &SegmentReader) -> tantivy::Result<Arc<FuzzyPostings>> {
        let key = PostingsKey {
            segment: segment.segment_id(),
            field: self.query.field,
            text: Arc::clone(&self.query.text),
            distance: self.query.distance,
        };
        let cache = &self.query.cache;
        if segment.max_doc() > MAX_CACHE_SEGMENT_DOCS || key.text.len() > MAX_CACHE_TOKEN_BYTES {
            return self.read_postings(segment, key).map(Arc::new);
        }
        let set = &cache.postings[cache.hasher.hash_one(&key) as usize % POSTINGS_CACHE_SETS];
        if let Some(postings) = set.find(|postings| postings.key == key) {
            return Ok(postings);
        }
        let postings = Arc::new(self.read_postings(segment, key)?);
        set.insert(Arc::clone(&postings));
        Ok(postings)
    }

    fn read_postings(
        &self,
        segment: &SegmentReader,
        key: PostingsKey,
    ) -> tantivy::Result<FuzzyPostings> {
        let index = segment.inverted_index(key.field)?;
        let automaton = self
            .automaton
            .get_or_init(|| EditAutomaton(self.query.cache.automaton(&key.text, key.distance)));
        let mut terms = index.terms().search(automaton).into_stream()?;
        let mut matches = BitSet::with_max_value(segment.max_doc());
        let mut exact = None;
        let mut one_edit = None;
        let mut postings = None;

        while let Some((text, info)) = terms.next() {
            let closer = match automaton.0.eval(text) {
                Distance::Exact(0) => Some(&mut exact),
                Distance::Exact(1) if key.distance == 2 => Some(&mut one_edit),
                _ => None,
            };
            let mut closer = closer
                .map(|set| set.get_or_insert_with(|| BitSet::with_max_value(segment.max_doc())));
            for_each_posting_block(&index, info, &mut postings, |docs| {
                for &doc in docs {
                    matches.insert(doc);
                }
                if let Some(closer) = &mut closer {
                    for &doc in docs {
                        closer.insert(doc);
                    }
                }
            })?;
        }

        Ok(FuzzyPostings {
            key,
            matches,
            exact,
            one_edit,
        })
    }
}

impl Weight for FuzzyWeight {
    fn scorer(&self, segment: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let postings = self.postings(segment)?;
        let matches = BitSetDocSet::from(postings.matches.clone());
        if !self.scored {
            return Ok(Box::new(ConstScorer::new(matches, boost)));
        }
        Ok(Box::new(FuzzyScorer {
            matches,
            postings,
            boost,
        }))
    }

    fn explain(&self, segment: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.scorer(segment, 1.0)?;
        if scorer.doc() <= doc && scorer.seek(doc) == doc {
            Ok(Explanation::new("Best token edit distance", scorer.score()))
        } else {
            Err(TantivyError::InvalidArgument(
                "Document does not match the fuzzy token".into(),
            ))
        }
    }
}

struct FuzzyScorer {
    matches: BitSetDocSet,
    postings: Arc<FuzzyPostings>,
    boost: Score,
}

impl DocSet for FuzzyScorer {
    fn doc(&self) -> DocId {
        self.matches.doc()
    }

    fn advance(&mut self) -> DocId {
        self.matches.advance()
    }

    fn seek(&mut self, target: DocId) -> DocId {
        self.matches.seek(target)
    }

    fn size_hint(&self) -> u32 {
        self.matches.size_hint()
    }
}

impl Scorer for FuzzyScorer {
    fn score(&mut self) -> Score {
        // The previous Boolean query awarded one point for each distance
        // threshold satisfied. A document gets credit for its best token.
        let doc = self.doc();
        let points = if self
            .postings
            .exact
            .as_ref()
            .is_some_and(|matches| matches.contains(doc))
        {
            self.postings.key.distance + 1
        } else if self
            .postings
            .one_edit
            .as_ref()
            .is_some_and(|matches| matches.contains(doc))
        {
            2
        } else {
            1
        };
        Score::from(points) * self.boost
    }
}

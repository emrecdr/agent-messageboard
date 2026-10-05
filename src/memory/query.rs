//! Reading the index: the two retrieval lanes, search and resolution.
//!
//! `recent_for_project` is the recency lane and `concerning` the path lane;
//! D42 counts them separately because they are the two retrieval modes being
//! compared.

use super::*;

// ── Retrieval ───────────────────────────────────────────────────────────────

/// Every scope a session standing in `project` may be shown notes from.
///
/// **One list, one `IN`, no branch per scope.** This is D17's claim about the bus — four
/// addressing modes are one query — applied to the axis D81 created. The statement it replaces
/// read `(n.project = ?1 OR n.project = '')`, where `''` silently meant *a pattern*: the scope
/// was not a value being compared, it was an absence being pattern-matched, and a third scope had
/// nowhere to go.
///
/// **D82 appends the project's topics here and nowhere else**, which is the point of returning a
/// list rather than writing two disjuncts: the topic rung cost one line at the one place that
/// decides what a session can see.
///
/// Ordered nearest-first — the project, then its topics, then everywhere — which is the order
/// [`Nearness`] ranks them in. The SQL does not care; a reader does.
pub fn visible_scopes(project: &str, topics: &[String]) -> Vec<String> {
    let mut out = vec![project.to_string()];
    out.extend(
        topics
            .iter()
            .map(|t| format!("{}{t}", crate::address::TOPIC_SIGIL)),
    );
    out.push(crate::address::GLOBAL.to_string());
    out
}

/// `?n, ?n+1, …` — numbered so a dynamic `IN` list can sit beside fixed parameters without
/// either having to know how many the other used.
fn holes(start: usize, n: usize) -> String {
    (start..start + n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The most recent active notes visible from one project.
pub fn recent_for_project(
    conn: &Connection,
    project: &str,
    topics: &[String],
    limit: usize,
) -> Result<Vec<IndexedNote>> {
    // Observations and decisions at any scope this project can see. **`candidate` is absent by
    // construction** — the `IN` list is `INJECTABLE`, and a candidate that could be shown could
    // argue for its own promotion (D49).
    let kinds = injectable_sql();
    // Force ranks *within* the promoted tier and above recency: this is the statement that decides
    // which notes exist as far as the injection is concerned, because of the `LIMIT`.
    let force_order = force_order_sql("n.force");
    let scopes = visible_scopes(project, topics);
    let in_scope = holes(3, scopes.len());
    let sql_text = format!(
        "{SELECT_NOTE}
          WHERE n.kind IN ({kinds}) AND n.status = ?1 AND n.scope IN ({in_scope})
          ORDER BY (n.kind = '{OBSERVATION}'), {force_order}, n.created DESC LIMIT ?2"
    );
    let limit = limit as i64;
    let mut binds: Vec<&dyn rusqlite::ToSql> = vec![&ACTIVE, &limit];
    binds.extend(scopes.iter().map(|s| s as &dyn rusqlite::ToSql));
    let mut stmt = conn.prepare(&sql_text).map_err(sql("preparing a recall"))?;
    let rows = stmt
        .query_map(binds.as_slice(), row_to_note)
        .map_err(sql("running a recall"))?;
    Ok(rows.flatten().collect())
}

/// How many active notes exist — in one project, or everywhere.
///
/// The per-project count is what makes the cap honest: the caller selects with a `LIMIT`, so
/// this is the only thing that knows how many notes the injection did not show.
pub fn count_active(conn: &Connection, project: Option<&str>, topics: &[String]) -> Result<usize> {
    // **Counted over exactly what could be shown**, or the header lies. When injection grew to
    // include decisions and patterns, this still counted observations in one project and the
    // block rendered "2 of 1 note(s)" — and D43 makes this number the one that says how many were
    // hidden, so a wrong count is a wrong cap admission, not a cosmetic slip.
    // **Built from `injectable_sql` rather than rebuilt inline**, which it was: this function held
    // its own copy of the same four lines, so D51's "one source, so they cannot disagree again"
    // was true of the path lookup and the recency lane and not of the count that admits what they
    // hid. Exactly the divergence D51 recorded, in a third place, found while separating the axes.
    let kinds = injectable_sql();
    let scopes = project
        .map(|p| visible_scopes(p, topics))
        .unwrap_or_default();
    // `None` means everywhere, which is a *missing* filter rather than a wider one — an empty
    // `IN ()` matches nothing, so the clause has to disappear rather than be given no values.
    let where_scope = if scopes.is_empty() {
        String::new()
    } else {
        format!(" AND scope IN ({})", holes(2, scopes.len()))
    };
    let mut binds: Vec<&dyn rusqlite::ToSql> = vec![&ACTIVE];
    binds.extend(scopes.iter().map(|s| s as &dyn rusqlite::ToSql));
    let n: i64 = conn
        .query_row(
            &format!(
                "SELECT count(*) FROM notes WHERE kind IN ({kinds}) AND status = ?1{where_scope}"
            ),
            binds.as_slice(),
            |r| r.get(0),
        )
        .map_err(sql("counting notes"))?;
    Ok(n as usize)
}

/// How many rows a path lookup will pull back before it stops counting exactly.
///
/// Eight times the cap. Below this the "and N more" line is **exact**; above it, the count falls
/// back to a `count(*)` over the same loose predicate, which can over-count only in the case the
/// Rust filter exists for (`src/auth` against `src/authz.rs`). Bounded work on the hottest hook
/// in the system matters more than an exact number in a case where "and 992 more" is already the
/// least of the reader's problems.
pub(crate) const PATH_LOOKUP_WINDOW: usize = MAX_INJECTED * 8;

/// How many notes the index holds for one project, whatever their status.
///
/// Compared against what is on disk to decide whether the index is behind. `count_active` cannot
/// answer that: a superseded note is a file on disk and not an active row, so the two legitimately
/// differ and the difference would read as drift.
pub fn count_indexed(conn: &Connection, project: &str) -> Result<usize> {
    let n: i64 = conn
        .query_row(
            "SELECT count(*) FROM notes WHERE kind = ?1 AND scope = ?2",
            params![OBSERVATION, project],
            |r| r.get(0),
        )
        .map_err(sql("counting indexed notes"))?;
    Ok(n as usize)
}

/// The `IN (...)` fragment naming every kind that may be shown.
///
/// **Built from [`INJECTABLE`] rather than written out**, because it was written out — once here
/// and once as a literal in the path lookup — and a mutation test proved the two had already
/// diverged in effect. Adding `candidate` to `INJECTABLE` did *not* leak candidates into an
/// injection, which sounds reassuring and is the opposite: the exclusion was being done by a
/// project filter that happens not to match the empty project, so the guard named in the code was
/// not the guard doing the work. One source, so they cannot disagree again (D51).
pub(crate) fn injectable_sql() -> String {
    kinds_sql(INJECTABLE)
}

/// The same fragment for any kind list, so the second axis cannot grow its own quoting rules.
pub(crate) fn kinds_sql(kinds: &[&str]) -> String {
    kinds
        .iter()
        .map(|k| format!("'{k}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How many notes the index has not seen, or `None` when it is current — D45's guard.
///
/// **A declined rebuild must be *stated*, never rendered as an empty vault.** Above
/// [`AUTO_INDEX_LIMIT`] `sync_dir` declines to rebuild and sets `skipped`; a vault the index has
/// never seen then renders as "no prior observations", which is a confident lie. The comparison
/// against `indexed` is what stops the notice firing when the index happens to be current anyway —
/// a vault kept up to date by hand does not nag.
///
/// **Extracted because it was a decision living in `src/main.rs`** with no unit test, on the
/// `SessionStart` path. `IndexStats::skipped` is the field D45 was written about: it had no reader
/// at all, and a 501-note vault reported itself empty.
pub fn index_is_behind(stats: &IndexStats, indexed: usize) -> Option<usize> {
    (stats.skipped && stats.scanned != indexed).then_some(stats.scanned)
}

/// The title and body of a note recording a failed tool call.
///
/// **The cap is the whole decision.** An error payload can be an entire compiler run, and a note
/// is not a log — without a bound one failure fills the vault and then the injection budget D24
/// exists to protect. Counted in `chars`, not bytes, so a multi-byte payload cannot be cut through
/// a character.
pub fn failure_note(tool: &str, detail: &str) -> (String, String) {
    (
        format!("{tool} failed"),
        detail.chars().take(FAILURE_DETAIL_MAX).collect(),
    )
}

/// The longest error detail kept from a failed tool call.
pub const FAILURE_DETAIL_MAX: usize = 600;

/// The coarse SQL that admits a `note_paths` row for the path bound at `param`.
///
/// **One string, used by every path lookup, because the alternative had already been written out
/// twice.** `concerning` and `concerning_kind` carried byte-identical copies differing only in
/// their bind index, and a fourth clause had to be added to both. Counting the sites that apply a
/// rule is this repository's own check for that shape, so the rule stops being copied.
///
/// **It over-selects on purpose and [`path_matches`] has the final say.** The last clause admits
/// any row whose pattern's literal head is a prefix of the queried path — `src/memory/**` is
/// considered for `src/memory/index.rs` and not for `docs/DESIGN.md` — which is coarse in two
/// directions and safe in both. `LIKE` reads `_` as a wildcard, so `src/my_mod/*` is also offered
/// `src/myXmod/a.rs`; and a pattern whose head is empty (`**/*.rs`) is offered every path. Both
/// merely widen the window the pure predicate then narrows. **Under-selecting would be the fatal
/// direction** — a row excluded here is never seen by `path_matches` at all.
pub fn path_prefilter(param: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM note_paths p
                  WHERE p.kind = n.kind AND p.scope = n.scope AND p.slug = n.slug
                    AND (p.path_glob = {param} OR p.path_glob LIKE {param} || '%'
                         OR {param} LIKE p.path_glob || '%'
                         OR (instr(p.path_glob, '*') > 0
                             AND {param} LIKE substr(p.path_glob, 1, instr(p.path_glob, '*') - 1) || '%')))"
    )
}

/// Notes concerning a path, in any project on this machine, and how many there are in total.
///
/// **The SQL over-selects and [`path_matches`] decides.** Re-expressing that rule in SQL would be
/// a second copy of one with a known sharp edge, so the query narrows with `LIKE` for the index's
/// sake ([`path_prefilter`]) and the pure function has the final say.
///
/// It used to say `claims::overlaps` decided, and it did until patterns arrived. `path_matches`
/// still *is* `claims::overlaps` for every declaration without a `*` — `src/a` must not cover
/// `src/abc.rs` — and is a glob matcher for the rest. **The name in this sentence is the whole
/// difference between the two rules, which is why it was worth changing rather than leaving as a
/// near-enough description.**
///
/// **Bounded — and the bound did not make it faster, which is worth saying out loud.** The
/// unbounded version fetched every matching note, each with a `group_concat` subquery, to display
/// eight. Windowing that fetch was expected to pay and **measured as no change at all**
/// (`MEASUREMENTS.md` M9): at 1,000 notes about one path the cost is the counting scan, not the
/// rows. The window stays because unbounded work on the hook that fires before every file tool
/// call is a hazard whatever today's constant factor is — but it is a design property, not a
/// speedup, and quoting it as one would be the error M5 and M7 already record.
///
/// The total travels back separately for the same reason `render_session` takes one (D43): a
/// renderer handed a windowed slice cannot know what the window hid.
pub fn concerning(conn: &Connection, path: &str) -> Result<(Vec<IndexedNote>, usize)> {
    let kinds = injectable_sql();
    let matches = &format!(
        "n.kind IN ({kinds}) AND n.status = ?1 AND {}",
        path_prefilter("?2")
    );
    let sql_text =
        format!("{SELECT_NOTE} WHERE {matches} ORDER BY n.created DESC LIMIT {PATH_LOOKUP_WINDOW}");
    let mut stmt = conn
        .prepare(&sql_text)
        .map_err(sql("preparing a path lookup"))?;
    let window: Vec<IndexedNote> = stmt
        .query_map(params![ACTIVE, path], row_to_note)
        .map_err(sql("running a path lookup"))?
        .flatten()
        .collect();
    let exhausted = window.len() == PATH_LOOKUP_WINDOW;
    let found: Vec<IndexedNote> = window
        .into_iter()
        .filter(|n| n.paths.iter().any(|g| path_matches(g, path)))
        .collect();

    // Only ask for a count when the window could not answer it. In every ordinary vault this
    // second query never runs.
    //
    // **It counts the coarse predicate, not the `overlaps` filter above, so it can overstate.** A
    // note whose glob shares a string prefix with `path` but not a segment boundary is counted
    // here and excluded from `found`. Making it exact means applying `overlaps` to every match,
    // which is the unbounded work the window exists to prevent — so the imprecision is the price
    // of the bound rather than an oversight. It only shows up past `PATH_LOOKUP_WINDOW` matches
    // for one path, and it overstates rather than hides, which is the safer direction for a
    // "…and N more" line. Said here because D67 is what happens when a comment omits this.
    let total = if exhausted {
        let n: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM notes n WHERE {matches}"),
                params![ACTIVE, path],
                |r| r.get(0),
            )
            .map_err(sql("counting a path lookup"))?;
        n as usize
    } else {
        found.len()
    };
    Ok((found, total))
}

/// Free-text recall over titles and note **bodies**.
///
/// **The index narrows; the file decides.** That is [`concerning`]'s pattern, for the same
/// reason: the column the SQL could match on does not hold the answer. `body_excerpt` is
/// `body.split("\n\n").next()` truncated to 240 characters, so matching it in SQL searched the
/// first paragraph of a note and nothing else — a word in paragraph two returned `no notes
/// match` while `grep` found it on disk, and that had been true since the column existed (D88).
///
/// The old comment here said "`LIKE`, not FTS5, and that is a scope decision rather than an
/// oversight", which framed the limit as lexical-versus-semantic. The limit was that most of the
/// note was never searched. **A false comment about a mechanism is worse than an absent one**:
/// this one made the gap look decided.
///
/// **Still not FTS5, and now for a reason that can be checked.** A contentless FTS5 table
/// (`content=''`) would satisfy D34 — it stores an index and returns NULL for every column, so
/// `rm board.db` still loses nothing — and it is the right answer at a corpus size this vault
/// has not reached. The old comment's own condition was "when the citation ledger says lexical
/// recall is what is missing", and until D89 the ledger could not say anything about recall at
/// all. Fix the defect, fix the instrument, then let the instrument choose.
///
/// **Strictly more than it returned before.** The excerpt is a prefix of the body, so every note
/// the old query matched this one matches too; an unreadable file falls back to the excerpt
/// rather than dropping the note.
pub fn search(
    conn: &Connection,
    query: Option<&str>,
    project: Option<&str>,
    limit: usize,
) -> Result<Vec<IndexedNote>> {
    // **[`SEARCHABLE`], not a literal.** This read `n.kind = ?1` bound to `OBSERVATION`, which
    // made every decision in the vault unfindable by `recall` — not by anyone's decision, just by
    // the kind the query was written against before there were others (D86).
    let kinds = kinds_sql(SEARCHABLE);
    // **No text predicate here, deliberately.** Narrowing on `body_excerpt` for the index's sake
    // is what `concerning` does with `path_glob` — but that column holds the whole value and this
    // one holds a prefix, so the same move would discard exactly the notes this function exists
    // to find. The ordering is the one the caller sees; `LIMIT` moves below the match.
    let sql_text = format!(
        "{SELECT_NOTE}
          WHERE n.kind IN ({kinds})
            AND (?1 IS NULL OR n.scope = ?1)
          ORDER BY (n.kind = '{CAPTURE}'), (n.status = 'active') DESC, n.created DESC"
    );
    let mut stmt = conn.prepare(&sql_text).map_err(sql("preparing a search"))?;
    let candidates = stmt
        .query_map(params![project], row_to_note)
        .map_err(sql("running a search"))?
        .flatten();

    // `text::search_terms`, not an inline split: the `searches` ledger's `terms` column stores
    // how many demands a query carried, and that number describes this matcher only while both
    // split on the same separator. Its test asserts the two against each other, so changing the
    // split here reddens it (D131, D136).
    //
    // An empty query is a browse, not a search that matched nothing — `recall` with no argument
    // lists the most recent notes and always answers, which is why the ledger stores 0 for it
    // rather than folding it in with genuine one-term queries.
    let terms = query.map(text::search_terms).unwrap_or_default();
    if terms.is_empty() {
        return Ok(candidates.take(limit).collect());
    }

    let vault = require_vault()?;
    // Allocated for what the caller asked for, not for the ceiling: a caller may pass any
    // `--limit`, and `limit * RANK_OVER_FETCH` as a capacity would let one argument reserve
    // memory for rows no vault has. The vector grows if the over-fetch actually fills.
    let ceiling = limit.saturating_mul(RANK_OVER_FETCH);
    let mut found: Vec<((usize, usize, usize), IndexedNote)> = Vec::with_capacity(limit);
    for n in candidates {
        // **Over-fetch, then rank, then cut** — the shape Anthropic's contextual-retrieval work
        // describes (retrieve ~150, rerank to 20). Stopping at `limit` is what ranking has to
        // give up: the first `limit` matches in *recency* order are not the best `limit`, and on
        // the real board 80 of 240 machine queries returned exactly the cap, so a third of them
        // were a recency slice of a larger match set with no way to say which rows mattered.
        //
        // **The worst case is unchanged, and that is what makes the factor affordable.** A query
        // matching nothing already reads every candidate — the loop simply never fills. This only
        // costs more for queries that *were* filling early, bounded at `RANK_OVER_FETCH` times
        // the caller's limit.
        if found.len() == ceiling {
            break;
        }
        if let Some(score) = note_score(&n, &vault, &terms) {
            found.push((score, n));
        }
    }
    // **Stable, and descending by key only.** `sort_by_key` is guaranteed stable in Rust, so notes
    // that tie on relevance keep the order the SQL gave them — captures last, active first, then
    // newest. That ordering is still doing the deciding for every query whose matches all score
    // alike, which is most one-term queries, so it must survive rather than be replaced.
    found.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
    Ok(found.into_iter().take(limit).map(|(_, n)| n).collect())
}

/// How well one note answers a query, reading its file to decide, or `None` if it does not.
///
/// The file read is the shell; [`text_matches`] and [`relevance`] are the decisions and are
/// tested without one. Membership is still [`text_matches`] alone — the score orders what already
/// matched and can never admit or exclude a note.
fn note_score(n: &IndexedNote, vault: &Path, terms: &[String]) -> Option<(usize, usize, usize)> {
    // The vault is truth and this one row disagrees with it — an index entry whose file is
    // gone or unreadable. Falling back to the excerpt returns what the old query would have,
    // so a broken file narrows the search instead of emptying it. The title still travels,
    // because a title match never needed the file and must not start needing it here.
    let text = std::fs::read_to_string(vault.join(&n.vault_path))
        .unwrap_or_else(|_| n.excerpt.clone().unwrap_or_default());
    // Folded once and asked twice. Going through `text_matches` and then `relevance` would fold
    // every body a second time, which measured as the whole of this change's cost.
    let (title, body) = haystacks(&n.title, &text);
    present(&title, &body, terms).then(|| score(&title, &body, terms))
}

/// Whether a note answers a query: **every term present, anywhere in its title or body** (D136).
///
/// **All of them, in any order, and that is the change.** This asked for one contiguous string
/// until D136, so a note could not be found by two words from its own title unless they happened
/// to be adjacent — 0 of 73 measured against the real vault, against 73 of 73 for this rule. It
/// is a strict widening: a body containing `"glob anchors"` contiguously contains `glob` and
/// `anchors` separately, so nothing findable before is unfindable now.
/// `a_widening_can_never_lose_a_note_the_old_matcher_found` pins that direction, because a "fix"
/// to retrieval that silently drops results is the shape this project treats as its worst.
///
/// **Title and body are one haystack, not two tests.** They were `title.contains() ||
/// body.contains()`, which under a per-term rule would refuse a query whose terms are split
/// across the two — the commonest phrasing there is, since a title names the subject and the body
/// names the detail.
///
/// **The body, not the whole file, and that half is unchanged.** Frontmatter carries the id, the
/// slug and every path the note declares, so matching it would make `recall rs` return every note
/// that touches a `.rs` file — which is what `--file` is for, and answering it here would make two
/// commands quietly the same (D88). `title` is passed in from the index row rather than read back
/// out of the header, so widening the haystack does not reopen that door.
pub fn text_matches(title: &str, file_text: &str, terms: &[String]) -> bool {
    let (title, body) = haystacks(title, file_text);
    present(&title, &body, terms)
}

/// The two haystacks a query is matched against, folded once.
///
/// **One lowercasing, because the hot path needs both answers from it.** `note_score` asks for
/// membership and then for a rank, and each used to fold the whole note text itself — two
/// allocations of every body, per note, for a hundred notes on a saturating query. Measured at
/// `+2.2 ms`; this is what spends it once.
fn haystacks(title: &str, file_text: &str) -> (String, String) {
    let body = split_frontmatter(file_text).map_or(file_text, |(_, body)| body);
    (title.to_lowercase(), body.to_lowercase())
}

/// D136's rule, over folded haystacks: **every term present, in the title or the body.**
///
/// **Two `contains` calls rather than one over `"{title}\n{body}"`, and they are equivalent.** A
/// term can never contain whitespace — `text::search_terms` is `split_whitespace()` — so no term
/// can straddle the newline the concatenation used to introduce, and the disjunction asks exactly
/// what the joined haystack asked. That premise is load-bearing and therefore pinned by
/// `a_term_can_never_span_the_two_haystacks`: if the splitter ever yields a term with a space in
/// it, this becomes a silent narrowing rather than a refactor.
fn present(title: &str, body: &str, terms: &[String]) -> bool {
    terms
        .iter()
        .all(|t| title.contains(t.as_str()) || body.contains(t.as_str()))
}

/// How many matches to read before ranking, as a multiple of the caller's limit.
///
/// **Four, and the number is bounded by measurement rather than taste.** Anthropic's
/// contextual-retrieval work over-fetches about 7.5× (retrieve 150, rerank to 20) against corpora
/// where retrieval quality is the whole system. This vault is two orders of magnitude smaller, so
/// the factor buys ranking headroom rather than recall, and its only cost is file reads on
/// queries that would otherwise have exited early.
///
/// **It cannot make the worst case worse.** A query matching nothing already reads every
/// candidate, because the loop never fills — so the ceiling only binds queries that were
/// finishing early, and at `--limit 25` it reads at most 100 matching notes instead of 25.
const RANK_OVER_FETCH: usize = 4;

/// Past this many occurrences of one term, a note is long rather than relevant.
///
/// **Saturation instead of raw term frequency, and the cap is the whole reason.** Counting
/// occurrences without a ceiling ranks by length: this vault's notes run from a few hundred bytes
/// to several thousand, so a passing mention in a long note would outscore a short note about
/// nothing else. Every ranking function in the field solves this — BM25 with a saturating `k1`
/// term and an explicit length normaliser — and a hard cap is the crude version that needs no
/// document-length statistics, no corpus-wide IDF table, and therefore no schema change (D34).
const OCCURRENCE_CAP: usize = 8;

/// How relevant one note is to one query, as a sort key. Higher is better.
///
/// **A tuple compared lexicographically, not a weighted scalar.** A scalar needs weights that
/// hold for every query length — `TITLE_WEIGHT * title_terms + body_terms + occurrences` is only
/// correct while the weight exceeds everything below it, which is a constant that has to be
/// re-derived each time a component is added and is silently wrong if it is not. Rust compares
/// tuples field by field, so the precedence is in the type rather than in arithmetic nobody
/// re-checks.
///
/// The fields, in the order they decide:
///
/// 1. **Terms in the title.** A title here is a whole sentence a person wrote to say what the
///    note is *about*, so a term appearing in one is the strongest signal the vault has. This is
///    the field that does the work: it is what floats "A gate's fixture written against the
///    reader" above thirty notes that merely mention the word *fixture*.
/// 2. **Terms in the body.** Separates a note that discusses every term from one that satisfies
///    D136 through the title alone.
/// 3. **Occurrences, saturated at [`OCCURRENCE_CAP`].**
///
/// **What this deliberately is not.** No IDF: that needs corpus-wide document frequencies, which
/// means either a scan per query or a column the index is forbidden to hold (D34). No proximity:
/// D136 settled that adjacency is not a retrieval rule, and reintroducing it as a *score* would
/// re-litigate a decision through the back door. This ranks what is already returned and changes
/// nothing about what matches — `text_matches` remains the only thing that decides membership.
///
/// Pure, and tested without a filesystem, for the same reason `text_matches` is: the file read is
/// the shell and this is the decision.
pub fn relevance(title: &str, file_text: &str, terms: &[String]) -> (usize, usize, usize) {
    let (title, body) = haystacks(title, file_text);
    score(&title, &body, terms)
}

/// [`relevance`]'s arithmetic over haystacks already folded, so the hot path folds once.
fn score(title: &str, body: &str, terms: &[String]) -> (usize, usize, usize) {
    let in_title = terms.iter().filter(|t| title.contains(t.as_str())).count();
    let in_body = terms.iter().filter(|t| body.contains(t.as_str())).count();
    let occurrences = terms
        .iter()
        .map(|t| {
            let n = title.matches(t.as_str()).count() + body.matches(t.as_str()).count();
            n.min(OCCURRENCE_CAP)
        })
        .sum();
    (in_title, in_body, occurrences)
}

/// Turn a user-supplied id into an exact one, or say why it cannot.
///
/// Ambiguity is an error naming the candidates, never a guess. A wrong resolution here would
/// attach a citation to the wrong note and quietly corrupt the only receipt this feature has.
pub fn resolve(conn: &Connection, input: &str) -> Result<NoteId> {
    // **An id that names its kind is already unambiguous, so parse it rather than re-deriving
    // the shape from a `rsplit_once`.** This used `split_id` and bound `OBSERVATION`, so
    // `capture/nest/slug` split into a *scope* called `capture/nest`, matched nothing, and
    // returned "no such note" — while D86 recorded captures as addressable and the e2e test
    // asserted exactly that in a comment. A decision was equally unreachable, and had been since
    // D81 created one. `parse_id` is the function that already knows every id shape, and using
    // it here is what makes `display` and `--cites` agree.
    if let Some(id) = parse_id(input) {
        let found: i64 = conn
            .query_row(
                "SELECT count(*) FROM notes WHERE kind = ?1 AND scope = ?2 AND slug = ?3",
                params![id.kind, id.scope, id.slug],
                |r| r.get(0),
            )
            .map_err(sql("resolving a note id"))?;
        if found == 0 {
            return Err(Error::NoSuchNote(input.to_string()));
        }
        return Ok(id);
    }
    // `parse_id` declined: either a bare slug, or something qualified that names no kind we
    // have. The second must stay an error rather than falling through to the slug search, or
    // `nonsense/x/y` would quietly resolve whatever note happened to be called `y`.
    let (qualifier, slug) = split_id(input);
    if qualifier.is_some() {
        return Err(Error::NoSuchNote(input.to_string()));
    }
    // A bare slug, against every kind a person can name — the same list `recall` searches, so
    // anything findable is citable. Ambiguity is an error, never a pick (D50).
    let kinds = kinds_sql(SEARCHABLE);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT kind, scope FROM notes WHERE kind IN ({kinds}) AND slug = ?1
              ORDER BY kind, scope"
        ))
        .map_err(sql("resolving a note id"))?;
    let found: Vec<NoteId> = stmt
        .query_map(params![slug], |r| {
            Ok(NoteId::scoped(
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
                &slug,
            ))
        })
        .map_err(sql("resolving a note id"))?
        .flatten()
        .collect();
    match found.len() {
        0 => Err(Error::NoSuchNote(input.to_string())),
        1 => Ok(found[0].clone()),
        // Shown as full ids rather than bare scopes: with more than one kind reachable, a list of
        // scopes no longer tells the caller what to type.
        _ => Err(Error::AmbiguousNote {
            slug,
            projects: found
                .iter()
                .map(NoteId::display)
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

/// What lies outside the scope a miss was searched in.
///
/// **Three outcomes, not two, and a bare count could not tell two of them apart** (D89). "I did
/// not look elsewhere" and "I looked elsewhere and found nothing" are opposite answers that a
/// `usize` renders identically as `0` — which is the exact confusion this type exists to prevent,
/// on the surface where that confusion was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Elsewhere {
    /// The search was already unscoped, so there is nowhere else it could have looked.
    Everywhere,
    /// Scoped to one project. `matching` is how many notes the *same query* finds outside it.
    Beyond { project: String, matching: usize },
}

/// `amb memory recall`'s human output.
///
/// **Pure, for D92's reason**, and the empty case is the one that matters.
///
/// **`no notes match` was printed while 182 notes sat in other scopes** — D89's own rule ("a miss
/// and an absence must not print the same sentence") applied to `amb inbox` and not to the
/// command the memory banner tells every agent to run. The reader's next move after a bare miss
/// is to stop looking, so a scoped miss now names its scope and says what a wider search would
/// find. Rendering only; what is *searched* is unchanged.
///
/// A retired note is shown with its status rather than hidden: `recall` is a person asking, and
/// the superseded thing is often exactly what they are looking for. That is the opposite of the
/// injection rule, where retired notes are excluded, and the divergence is deliberate.
pub fn render_recall(notes: &[IndexedNote], at: f64, elsewhere: &Elsewhere) -> String {
    if notes.is_empty() {
        return match elsewhere {
            Elsewhere::Everywhere => "no notes match anywhere in the vault\n".into(),
            // Naming the remedy, because a reader who has just been handed a zero needs to know
            // which kind it is and what to do about it.
            Elsewhere::Beyond { project, matching } if *matching > 0 => format!(
                "no notes match in {project} — {matching} elsewhere in the vault do; \
                 `--all-projects` searches every project\n"
            ),
            Elsewhere::Beyond { project, .. } => {
                format!("no notes match in {project}, and none in any other project either\n")
            }
        };
    }
    let mut out = String::new();
    for n in notes {
        out.push_str(&format!(
            "{} · {}{} — {}\n",
            n.id.display(),
            age(n.created, at),
            if n.status == ACTIVE {
                String::new()
            } else {
                format!(" [{}]", n.status)
            },
            n.title
        ));
        if !n.paths.is_empty() {
            out.push_str(&format!("    {}\n", n.paths.join(", ")));
        }
    }
    out
}

#[cfg(test)]
mod tests {

    fn recalled(slug: &str, status: &str, paths: &[&str]) -> IndexedNote {
        IndexedNote {
            id: NoteId::observation("nest", slug),
            title: "a title".into(),
            status: status.into(),
            created: 0.0,
            vault_path: format!("projects/nest/{slug}.md"),
            excerpt: None,
            paths: paths.iter().map(|p| (*p).to_string()).collect(),
            force: ADVICE.into(),
        }
    }

    /// **A search that found nothing must say so.**
    ///
    /// D89 exists because "nobody asked" and "somebody asked and the search missed" were printing
    /// the same zero. This is that rule on the human surface: no output at all is what a command
    /// that never ran looks like.
    #[test]
    fn a_search_that_matched_nothing_says_so_rather_than_printing_nothing() {
        assert_eq!(
            render_recall(&[], 0.0, &Elsewhere::Everywhere),
            "no notes match anywhere in the vault\n"
        );
    }

    /// A miss and an absence must not print the same sentence — and there are **three** of them.
    ///
    /// D89's rule reached `amb inbox` and not this command, so `no notes match` printed while 182
    /// notes sat in other scopes. The reader's next move after a bare miss is to stop looking, so
    /// the three outcomes have to be distinguishable: nothing anywhere, nothing here but
    /// something over there, and nothing here *or* there.
    ///
    /// A truth table rather than a needle list, so each row's presence proves the others' absence
    /// is real (M27) — a set of "does not contain" assertions would pass on a renderer that had
    /// stopped emitting the block entirely.
    #[test]
    fn a_scoped_miss_names_its_scope_and_says_what_a_wider_search_would_find() {
        let cases = [
            (Elsewhere::Everywhere, "anywhere in the vault", ""),
            (
                Elsewhere::Beyond {
                    project: "probeproj".into(),
                    matching: 182,
                },
                "no notes match in probeproj",
                "182 elsewhere",
            ),
            (
                Elsewhere::Beyond {
                    project: "probeproj".into(),
                    matching: 0,
                },
                "none in any other project either",
                "",
            ),
        ];
        let mut seen: Vec<String> = Vec::new();
        for (elsewhere, must, also) in cases {
            let out = render_recall(&[], 0.0, &elsewhere);
            crate::assert_rendered_shape("render_recall", &out);
            assert!(out.contains(must), "{elsewhere:?}: {out}");
            assert!(out.contains(also), "{elsewhere:?}: {out}");
            // The remedy is only named when there is somewhere to go.
            assert_eq!(
                out.contains("--all-projects"),
                matches!(elsewhere, Elsewhere::Beyond { matching, .. } if matching > 0),
                "the remedy is named exactly when it would help: {out}"
            );
            seen.push(out);
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 3, "the three outcomes must be distinguishable");
    }

    /// **Retired notes are shown here, and hidden from injection.** The divergence is the point:
    /// a person asking `recall` is often looking for exactly the superseded thing, whereas a
    /// session being injected into has not asked for anything.
    #[test]
    fn recall_shows_a_retired_note_and_marks_it_as_retired() {
        let active = render_recall(&[recalled("a", ACTIVE, &[])], 0.0, &Elsewhere::Everywhere);
        crate::assert_rendered_shape("render_recall", &active);
        assert!(
            !active.contains('['),
            "an active note is unadorned: {active}"
        );

        let retired = render_recall(
            &[recalled("a", "superseded", &[])],
            0.0,
            &Elsewhere::Everywhere,
        );
        assert!(retired.contains("[superseded]"), "{retired}");
        assert!(
            retired.contains("nest/a"),
            "and it is still reachable, not filtered out: {retired}"
        );
    }

    #[test]
    fn the_paths_line_appears_only_when_the_note_declares_paths() {
        assert!(
            !render_recall(&[recalled("a", ACTIVE, &[])], 0.0, &Elsewhere::Everywhere)
                .contains("    ")
        );
        let with = render_recall(
            &[recalled("a", ACTIVE, &["src/a.rs", "src/b.rs"])],
            0.0,
            &Elsewhere::Everywhere,
        );
        assert!(with.contains("    src/a.rs, src/b.rs"), "{with}");
    }
    /// A file with the header this vault actually writes, for the matcher tests below.
    ///
    /// The title lives in frontmatter *and* is passed to [`text_matches`] separately, exactly as
    /// `note_score` does it from the index row — so these tests exercise the real two-argument
    /// shape rather than a convenient one.
    const HEADER_AND_BODY: &str = "---\nid: \"nest/2026-08-29-x\"\nscope: \"nest\"\n\
        title: \"a note\"\nfiles:\n  - src/wren.rs\n---\n\n\
        First paragraph.\n\nZEBRAFINCH is in the second.\n";

    fn terms(q: &str) -> Vec<String> {
        crate::memory::search_terms(q)
    }

    /// **The premise that lets one `contains` become two.**
    ///
    /// [`present`] asks the title and the body separately where it used to ask
    /// `"{title}\n{body}"` once. The two are equivalent only because no term can straddle that
    /// newline, and the only reason none can is that [`crate::memory::search_terms`] splits on
    /// whitespace. That is an invariant in another module, relied on here, and a plausible future
    /// change to it — quoted phrases, say, which D136 explicitly considered — would turn this from
    /// a refactor into a silent narrowing: a two-word term would stop matching a note whose title
    /// ends with the first word.
    ///
    /// Asserted rather than assumed, and in this file, because this is the file that would be
    /// wrong.
    #[test]
    fn a_term_can_never_span_the_two_haystacks() {
        for q in [
            "glob anchors",
            "  leading and trailing  ",
            "tabs\tand\nnewlines",
            "ONE",
        ] {
            for t in terms(q) {
                assert!(
                    !t.chars().any(char::is_whitespace),
                    "term {t:?} from query {q:?} carries whitespace, so it could span the title / \
                     body boundary that `present` no longer joins"
                );
            }
        }
    }

    /// **The refactor is equivalent on the rule it carries, checked against the old spelling.**
    ///
    /// `present` replaced a `contains` over the joined haystack. The claim is equivalence, so the
    /// test states it as equivalence rather than re-asserting D136's cases a second time: the old
    /// expression is written out here and the two must agree on every fixture, including the
    /// boundary case the change could plausibly have broken.
    #[test]
    fn asking_the_two_haystacks_separately_answers_what_the_joined_one_did() {
        let joined = |title: &str, file_text: &str, terms: &[String]| {
            let body = super::split_frontmatter(file_text).map_or(file_text, |(_, b)| b);
            let hay = format!("{title}\n{body}").to_lowercase();
            terms.iter().all(|t| hay.contains(t.as_str()))
        };
        let cases = [
            ("a note", HEADER_AND_BODY, "zebrafinch"),
            ("a note", HEADER_AND_BODY, "wren"),
            ("PANGOLIN", HEADER_AND_BODY, "pangolin zebrafinch"),
            // The boundary itself: the title's last word and the body's first, together.
            (
                "ends with first",
                "---\ntitle: x\n---\n\nsecond begins",
                "first second",
            ),
            (
                "ends with first",
                "---\ntitle: x\n---\n\nsecond begins",
                "firstsecond",
            ),
        ];
        for (title, text, q) in cases {
            let t = terms(q);
            assert_eq!(
                text_matches(title, text, &t),
                joined(title, text, &t),
                "the two spellings disagree on {title:?} / {q:?}"
            );
        }
    }

    /// **The ranking as one strictly decreasing list, not as pairwise claims.**
    ///
    /// A ranking function's contract is an ordering, so asserting it as an ordering is what makes
    /// the test say the same thing the doc does. Pairwise assertions would pass against a
    /// function that ranks `a > b` and `b > c` and `c > a`; a sorted list cannot.
    ///
    /// Strictly decreasing, not merely non-increasing: `>=` would hold for a `relevance` that
    /// returned the same tuple for every note, which is exactly the degenerate case worth
    /// excluding — it is what the function did before it existed.
    #[test]
    fn relevance_ranks_a_title_match_over_a_body_match_over_a_passing_mention() {
        let t = terms("wren song");
        let doc = |s: &str| format!("---\ntitle: x\n---\n\n{s}");
        // **The second row exists to separate the first two fields, and the first fixture here
        // did not.** Every row was `(k, 2, _)` with `k` descending, so exchanging `in_title` and
        // `in_body` left the list monotone and the swap survived the whole suite. `(2, 1)` above
        // `(1, 2)` is the only shape that orders differently under the two spellings — the same
        // "numbers on which every operator agrees" defect M77 records, in the test written to
        // stop it.
        let ranked = [
            (
                "both terms titled, one in the body",
                relevance("wren song", &doc("wren only"), &t),
            ),
            (
                "one term titled, both in the body",
                relevance("wren", &doc("wren song"), &t),
            ),
            (
                "body only, said twice",
                relevance("a note", &doc("wren song wren song"), &t),
            ),
            (
                "body only, said once",
                relevance("a note", &doc("wren song"), &t),
            ),
        ];
        for w in ranked.windows(2) {
            let ((an, a), (bn, b)) = (w[0], w[1]);
            assert!(a > b, "{an} {a:?} must outrank {bn} {b:?}");
        }
    }

    /// **Occurrences saturate, so length cannot buy rank.**
    ///
    /// Raw term frequency ranks by document length, and this vault's notes differ by an order of
    /// magnitude in size. The cap is the crude stand-in for BM25's saturation and length
    /// normalisation, which need corpus statistics the index is forbidden to hold (D34).
    #[test]
    fn a_long_note_repeating_a_term_cannot_outrank_a_note_titled_for_it() {
        let t = terms("wren");
        let doc = |s: &str| format!("---\ntitle: x\n---\n\n{s}");
        let padded = relevance("a note", &doc(&"wren ".repeat(50)), &t);
        assert_eq!(
            padded.2,
            super::OCCURRENCE_CAP,
            "fifty mentions saturate rather than accumulate"
        );
        let titled = relevance("wren", &doc("wren"), &t);
        assert!(
            titled > padded,
            "a title match beats any amount of repetition: {titled:?} vs {padded:?}"
        );
    }

    /// **The frontmatter is not scored, for the same reason it is not matched.**
    ///
    /// `src/wren.rs` sits in this fixture's `files:` header, and the scope sits in `id:`. Scoring
    /// the raw file would make `recall wren` rank by a path — quietly duplicating `--file`, which
    /// is the door D88's fix was careful to leave shut. The two functions split the frontmatter
    /// separately, so this asserts the second one rather than assuming it inherited the first.
    #[test]
    fn the_header_is_outside_the_score_as_it_is_outside_the_match() {
        let t = terms("wren");
        assert_eq!(
            relevance("a note", HEADER_AND_BODY, &t),
            (0, 0, 0),
            "a term that appears only in the header scores nothing"
        );
        assert!(
            !text_matches("a note", HEADER_AND_BODY, &t),
            "and does not match either — the two must agree, or a note ranks without matching"
        );
    }

    /// The body is searched and the frontmatter is not — without a filesystem.
    ///
    /// [`note_score`] is the shell; this is the decision, so it is tested the way
    /// `address::parse` and `claims::overlaps` are.
    #[test]
    fn a_body_is_searched_and_a_header_is_not() {
        let f = HEADER_AND_BODY;
        assert!(
            text_matches("a note", f, &terms("first paragraph")),
            "case-insensitive"
        );
        assert!(
            text_matches("a note", f, &terms("zebrafinch")),
            "past the blank line"
        );
        assert!(
            !text_matches("a note", f, &terms("nest")),
            "the scope is frontmatter and must not match, or every note answers its own project"
        );
        assert!(
            !text_matches("a note", f, &terms("wren")),
            "a declared path is frontmatter too — matching it would quietly duplicate `--file`"
        );
        // The title comes from the index row, so it matches; the identical string sitting in the
        // header does not. Both halves are asserted, because only together do they say that the
        // title is searched *and* the header is not.
        assert!(text_matches("a note", f, &terms("a note")));
        assert!(
            !text_matches("", f, &terms("a note")),
            "with no title passed in, the header's copy must not answer for it"
        );
        // A file with no frontmatter at all is still searchable rather than invisible.
        assert!(text_matches(
            "",
            "bare text with ZEBRAFINCH",
            &terms("zebrafinch")
        ));
    }

    /// **Every term, in any order, across title and body — the whole of D136.**
    ///
    /// Measured before it was written: two words taken from a note's own title found that note
    /// 0 times in 73 under the contiguous matcher and 73 times in 73 under this one.
    #[test]
    fn every_term_must_be_present_and_adjacency_is_no_longer_required() {
        let f = HEADER_AND_BODY;
        assert!(
            text_matches("a note", f, &terms("first zebrafinch")),
            "two words the body separates by a paragraph break: the case that used to fail"
        );
        assert!(
            text_matches("a note", f, &terms("zebrafinch first")),
            "and order does not matter"
        );
        assert!(
            text_matches("a note", f, &terms("note zebrafinch")),
            "one term from the title and one from the body — title and body are one haystack"
        );
        assert!(
            !text_matches("a note", f, &terms("zebrafinch kingfisher")),
            "AND, not OR: one term present is not a match, or every query answers"
        );
        assert!(
            text_matches("a note", f, &terms("first paragraph")),
            "a phrase that IS contiguous still matches, because its terms are still both present"
        );
    }

    /// **A widening must never lose a result, and that direction is the assertion.**
    ///
    /// The old matcher asked for one contiguous string. Anything containing that string contains
    /// each of its whitespace-separated parts, so the new rule returns a superset — verified
    /// across 328 generated queries against the real vault before the change, 0 losses. This
    /// pins the property rather than the sample: a "fix" to retrieval that silently drops
    /// results is this project's worst shape, and a recall test that only checks new hits would
    /// stay green through exactly that.
    #[test]
    fn a_widening_can_never_lose_a_note_the_old_matcher_found() {
        // **The old rule, spelled out: title OR body, each asked for the whole query
        // contiguously.** Two separate `contains` calls, never one joined haystack — modelling it
        // as a join would invent matches that spanned the title/body boundary and the old matcher
        // could not make, which would make this assertion stricter than the claim it is named for.
        let old_matcher = |title: &str, body: &str, q: &str| {
            let q = q.to_lowercase();
            title.to_lowercase().contains(&q) || body.to_lowercase().contains(&q)
        };

        // `wren` appears in the TITLE and in no body. Without it every query here is answerable
        // from the body alone, and dropping the title from the haystack survives the whole test —
        // measured: it did, and two other tests in this module caught it while this one passed.
        // A fixture that never reaches the branch is M17's shape, and naming a test after the
        // rule does not make it reach it.
        let title = "wren observations";
        let bodies = [
            "glob anchors are declared per note",
            "GLOB ANCHORS shouted",
            "anchors come before globs here",
            "neither word",
            "glob",
            "",
        ];
        let mut reached_title = 0;
        for q in [
            "glob anchors",
            "glob",
            "anchors",
            "per note",
            "GLOB",
            "wren",
            "WREN",
            "wren observations",
        ] {
            for body in bodies {
                let old_hit = old_matcher(title, body, q);
                if old_hit && !body.to_lowercase().contains(&q.to_lowercase()) {
                    reached_title += 1;
                }
                assert!(
                    !old_hit || text_matches(title, body, &terms(q)),
                    "the old matcher found {q:?} in title {title:?} / body {body:?} \
                     and the new one lost it"
                );
            }
        }
        assert!(
            reached_title > 0,
            "no case in this fixture was answered by the title alone, so the assertion above \
             proves nothing about half the haystack — the premise this test needs is its own"
        );
    }

    use super::*;

    /// D45: a declined rebuild is stated, never rendered as an empty vault.
    #[test]
    fn a_declined_rebuild_is_reported_unless_the_index_is_current_anyway() {
        let stats = |skipped, scanned| IndexStats {
            scanned,
            skipped,
            ..IndexStats::default()
        };
        assert_eq!(
            index_is_behind(&stats(true, 501), 0),
            Some(501),
            "a vault the index has never seen must not render as 'no prior observations'"
        );
        assert_eq!(
            index_is_behind(&stats(true, 501), 501),
            None,
            "an index kept current by hand does not nag about the bound"
        );
        assert_eq!(
            index_is_behind(&stats(false, 501), 0),
            None,
            "a rebuild that actually ran is not behind"
        );
    }
    /// The cap is the decision, and it counts characters so a multi-byte payload is not cut
    /// through one.
    #[test]
    fn a_failure_note_is_titled_and_capped() {
        let (title, detail) = failure_note("Bash", "boom");
        assert_eq!(title, "Bash failed");
        assert_eq!(detail, "boom");

        let long = "é".repeat(FAILURE_DETAIL_MAX * 2);
        let (_, detail) = failure_note("Edit", &long);
        assert_eq!(
            detail.chars().count(),
            FAILURE_DETAIL_MAX,
            "counted in chars, not bytes — a note is not a log"
        );
        assert!(detail.chars().all(|c| c == 'é'), "no character was split");
    }

    /// A vault directory holding `notes`, each declaring `files` in its frontmatter, indexed by
    /// the production writer — [`concerning`] and [`resolve`] read what `reindex` wrote, not
    /// hand-built rows that could drift from the schema.
    fn indexed_vault(notes: &[(&str, &str)]) -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = crate::db::open_at(&dir.path().join("board.db")).expect("open");
        let notes_dir = dir.path().join(vault_dir(OBSERVATION, "nest"));
        std::fs::create_dir_all(&notes_dir).expect("vault dir");
        for (slug, file) in notes {
            std::fs::write(
                notes_dir.join(format!("{slug}.md")),
                format!("---\nscope: nest\ntitle: t\nfiles:\n  - {file}\n---\nbody\n"),
            )
            .expect("note");
        }
        crate::memory::reindex(&conn, dir.path(), 0.0).expect("index");
        (dir, conn)
    }

    /// **Below the window the count is exact, and a string prefix is not a match.**
    ///
    /// Two mutants lived through everything else here, and they are the two halves of the
    /// windowing rule. `PATH_LOOKUP_WINDOW`'s `* 8` became `+ 8` and nothing noticed, because no
    /// fixture held more notes than any mis-spelling of the bound — the window was a size nothing
    /// had ever measured. And `exhausted`'s `==` became `!=`, so the count(*) fallback ran on
    /// every ordinary vault and `total` silently switched to the coarse predicate — observable
    /// only when coarse and filtered disagree, and no fixture had a note whose glob shares a
    /// string prefix with the path without sharing a segment boundary.
    ///
    /// So the fixture is the middle state both mutants need (M27's rule, from the other side):
    /// more matching notes than `MAX_INJECTED + 8`, fewer than `MAX_INJECTED * 8`, plus the
    /// docstring's own `src/auth`-vs-`src/authz.rs` shape. The first assertion reddens the
    /// shrunken window, the second reddens the always-exhausted flip.
    #[test]
    fn a_lookup_below_the_window_is_exact_and_a_prefix_is_not_a_match() {
        let n = MAX_INJECTED + 9;
        let mut notes: Vec<(String, &str)> = (0..n)
            .map(|i| (format!("2026-08-01-n{i:02}"), "src/deep/thing.rs"))
            .collect();
        // Coarse-matches the path (`src/deep/thing.rs` LIKE 'src/deep/thing' || '%'), and
        // `overlaps` rejects it: `thing` against `thing.rs` is no segment boundary.
        notes.push(("2026-08-01-prefix".into(), "src/deep/thing"));
        let borrowed: Vec<(&str, &str)> = notes.iter().map(|(s, f)| (s.as_str(), *f)).collect();
        let (_dir, conn) = indexed_vault(&borrowed);

        let (found, total) = concerning(&conn, "src/deep/thing.rs").expect("lookup");
        assert_eq!(
            found.len(),
            n,
            "every note on the path, none truncated by a mis-sized window"
        );
        assert_eq!(
            total, n,
            "below the window the total is found.len(), never the coarse count"
        );
    }

    /// **A unique bare slug resolves.** The `1 =>` arm of [`resolve`]'s match was the one arm no
    /// test reached: deleting it sent a unique slug to the ambiguity error, turning every
    /// `--cites <slug>` on the vault's ordinary shape into a refusal. The zero and many arms were
    /// already guarded; this is the presence row that proves the happy path exists.
    #[test]
    fn a_unique_bare_slug_resolves_rather_than_reading_as_ambiguous() {
        let (_dir, conn) = indexed_vault(&[("2026-08-01-only-here", "src/a.rs")]);
        assert_eq!(
            resolve(&conn, "2026-08-01-only-here").expect("one match is a resolution"),
            NoteId::observation("nest", "2026-08-01-only-here"),
        );
    }
}

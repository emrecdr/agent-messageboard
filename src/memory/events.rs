//! The ledger: what was injected, what was cited, and the receipt over both.
//!
//! `note_events` carries no foreign key to `notes` on purpose — it records
//! what a *session* was shown, and that stays true after the note is deleted.

use super::*;
use rusqlite::OptionalExtension;

// ── The citation ledger ─────────────────────────────────────────────────────

/// Where an injection came from — `SessionStart` or the `PreToolUse` file lookup.
///
/// **Kept apart for a better reason than the one it was introduced with.** The first version
/// split them because `PreToolUse` `additionalContext` was believed unverified: a partial reading
/// of the hooks reference had returned only `permissionDecision` for that event. Re-checked
/// against the full *Decision control* table on **2026-08-28**, `PreToolUse` lists
/// `additionalContext`, and the page states it is injected "into the system context before the
/// next model call". **The doubt was manufactured by a bad reading, not by evidence** (D42,
/// corrected).
///
/// The split stays because the two measure genuinely different things. `SessionStart` retrieves by
/// *recency* and guesses at relevance; `PreToolUse` retrieves by *path* against a file the agent
/// has just named. Their cite rates are the only evidence available for the plan's open question —
/// *is lexical, path-anchored recall enough for observations?* — and a single merged number
/// answers it for neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `SessionStart` — retrieval by recency, relevance guessed.
    Session,
    /// `PreToolUse` — retrieval by path, against a file the agent has just named.
    File,
}

impl Source {
    fn event(self) -> &'static str {
        match self {
            Source::Session => "injected",
            Source::File => "injected_file",
        }
    }
}

/// Record that these notes were put in front of this session.
///
/// **Written by the read path, which is the whole point.** claude-mem's `observations` table
/// carries a `relevance_count` column added for exactly this purpose; across 80,264 rows every
/// value is zero, because a counter the read path must remember to bump is a counter the read
/// path forgets. Writing the ledger *is* how injection happens here, so it cannot quietly become
/// decorative (D39).
///
/// The primary key makes a re-injection in the same session a no-op, so the denominator counts
/// notes shown to sessions rather than hook invocations.
pub fn record_injected(
    conn: &Connection,
    session: &str,
    ids: &[NoteId],
    at: f64,
    source: Source,
) -> Result<()> {
    // The count is meaningless here: the caller has nothing to tell anyone, and an injection that
    // was already recorded this session is the primary key doing its job (D77).
    record(conn, session, ids, source.event(), at)?;
    Ok(())
}

/// Record that this session says a note changed what it did.
///
/// **Returns how many rows were actually new**, which only matters on the one caller that reports
/// to a person. Citing the same note twice in one session is a no-op under the primary key — right
/// for the denominator (D77) and wrong to print as a fresh acknowledgement, because "recorded" and
/// "already on record" have different consequences for the reader. D87 had to make exactly that
/// distinction for `window --open`, and the reason generalises: a command that says the same thing
/// whether or not it did anything teaches you to stop reading it.
pub fn record_cited(conn: &Connection, session: &str, ids: &[NoteId], at: f64) -> Result<usize> {
    record(conn, session, ids, "cited", at)
}

fn record(conn: &Connection, session: &str, ids: &[NoteId], event: &str, at: f64) -> Result<usize> {
    let mut written = 0;
    for id in ids {
        // **Force is copied onto the event, not left to be joined at read time.** A note's force
        // can change; a join would re-attribute every past injection to its current level, and
        // "are rules cited more than advice" would be answered about a history that never
        // happened. Denormalised deliberately (D64). A note missing from the index — possible if
        // the file was removed between injection and citation — records `advice` rather than
        // failing the event, since losing the measurement is worse than mis-filing one row.
        let force: String = conn
            .query_row(
                "SELECT force FROM notes WHERE kind = ?1 AND scope = ?2 AND slug = ?3",
                params![id.kind, id.scope, id.slug],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| ADVICE.to_string());
        written += conn
            .execute(
                "INSERT OR IGNORE INTO note_events (session, kind, scope, slug, event, ts, force)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![session, id.kind, id.scope, id.slug, event, at, force],
            )
            .map_err(sql("recording a note event"))?;
    }
    Ok(written)
}

/// What `amb memory cite` did, so the text and the JSON cannot describe it differently (M26).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cited {
    /// Ids that resolved and are now on this session's ledger.
    pub ids: Vec<String>,
    /// How many of those were new. `ids.len() - recorded` were already there.
    pub recorded: usize,
}

impl Cited {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "cited": self.ids,
            "recorded": self.recorded,
            "already": self.ids.len() - self.recorded,
        })
    }
}

/// **Pure, and rendered beside [`Cited::to_json`]** so a change to one is visibly a change to the
/// other (D92). The count is the whole message, and a count whose only reader is a human report is
/// this codebase's recurring silent defect — `Redacted.removed` (M27), the capture marker (M51) and
/// `export.rs`'s `written` (M54) were all a working writer and an unasserted print. So the number
/// is tested at this distance rather than the sentence around it.
pub fn render_cited(c: &Cited) -> String {
    if c.ids.is_empty() {
        return "nothing to cite\n".to_string();
    }
    let already = c.ids.len() - c.recorded;
    let mut out = format!("recorded {} citation(s)\n", c.recorded);
    if already > 0 {
        // Said rather than folded into the first number, on D87's rule: a command that prints the
        // same sentence whether or not it changed anything is one nobody rereads. Citing twice in
        // a session is correct and is a no-op, and the reader is entitled to know which happened.
        out.push_str(&format!(
            "  {already} already on this session's ledger — a repeat cite is a no-op, not a second vote\n"
        ));
    }
    for id in &c.ids {
        out.push_str(&format!("  {id}\n"));
    }
    out
}

/// Phase 1's receipt. **Arithmetic, not impression.**
///
/// The question this whole design turns on is *did anything injected change what a session did?*
/// — and asking an agent about itself is exactly the shape devt's rule forbids ("a completion
/// claim without the id ledger is indistinguishable from a stale state"). So the answer is a
/// division.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Receipt {
    /// Distinct (session, note) pairs shown at `SessionStart` — retrieval by recency.
    pub injected: usize,
    /// Cites for a note this session was shown at `SessionStart`.
    pub cited: usize,
    /// Shown by the `PreToolUse` file lookup — retrieval by path.
    pub injected_file: usize,
    /// Cites for a note this session saw only through the file lookup.
    ///
    /// **Against `injected_file` this is evidence on the plan's open question** — whether
    /// path-anchored recall beats recency for observations, which no borrowed receipt covers.
    /// An earlier version of this comment called it *the first real evidence* and stopped there,
    /// which overstated it in a way that matters: the two lanes do not have the same exposure, so
    /// their ratios are not a like-for-like comparison. See [`Receipt::path_sessions`] and D74.
    pub cited_after_file: usize,
    /// Cites for a note this session was never shown — found through `amb memory recall`, or
    /// remembered from an earlier session. Counted apart so it cannot inflate a ratio it is not
    /// evidence for.
    pub unprompted: usize,
    pub sessions: usize,
    /// Sessions in which the recency lane fired at all.
    pub recency_sessions: usize,
    /// Sessions in which the path lane fired at all.
    ///
    /// **The two lanes have structurally different exposure, and without this the ratios printed
    /// beside them read as a fair comparison.** `SessionStart` fires once per session,
    /// unconditionally. `PreToolUse` fires only on `Read|Edit|Write|NotebookEdit`, so a session
    /// that reads its files through `Bash` raises the recency denominator and contributes nothing
    /// at all to the path one — not a failure of path anchoring, an absence of exposure.
    ///
    /// Measured on the real board, 2026-08-28: 29 recency events across 3 sessions, 8 path events
    /// across **1**. Reading `0/8 · 0.00` beside `4/29 · 0.14` as "path anchoring is losing" was
    /// the mistake this field exists to prevent (D74).
    pub path_sessions: usize,
    /// `(force, injected, cited)`, strongest first. **Read off the events rather than the notes**,
    /// so it reports the force each note actually carried when it was shown (D64).
    pub by_force: Vec<(String, usize, usize)>,
    /// Cites for a note this session was shown by **both** lanes — counted in [`Self::cited`] and
    /// deliberately not in [`Self::cited_after_file`].
    ///
    /// **The lane split has a tie-break, and until this field existed nothing said so.** A `cited`
    /// row carries session, kind, scope and slug — never how the note arrived. So a note injected
    /// at `SessionStart` *and* again before a file read, then cited once, could be credited to
    /// either lane. `receipt` credits it to recency, and excludes it from the path lane so the two
    /// numerators partition rather than double-count: `cited + cited_after_file + unprompted`
    /// equals the cites in the window, which is the property that made the choice look like
    /// bookkeeping.
    ///
    /// It is not bookkeeping when the ties are most of the evidence. Measured on the real board
    /// 2026-09-09: 11 of 20 cites in the open window were shown by both lanes. As credited,
    /// recency reads `0.12` against path's `0.05`; award the ties the other way and it is `0.02`
    /// against `0.14`. **The comparison `MEMORY-DESIGN.md` §6 calls the design's
    /// weakest-evidenced claim reverses on an attribution rule, not on the data.**
    ///
    /// D74 is the same failure one field over, and its remedy is the one taken here: publish the
    /// exposure beside the ratio rather than pick a better ratio. Every instance this project has
    /// catalogued sits in a *denominator* — which is why the four ratio questions in `CLAUDE.md`
    /// miss this one. Both denominators are honest and both are already printed with their session
    /// counts; the ambiguity is entirely in the numerator.
    pub cited_both_lanes: usize,
}

impl Receipt {
    /// The sentence that stops the two lane ratios being read as a comparison.
    ///
    /// **`None` when they genuinely are comparable**, so this is silent in the case it has
    /// nothing to add rather than decorating every receipt. A caveat printed unconditionally is
    /// one nobody reads by the third time, and D69 already had to move one *above* its ratio
    /// because a caveat underneath is read after the ratio has been believed.
    pub fn lane_caveat(&self) -> Option<String> {
        if self.injected == 0 && self.injected_file == 0 {
            return None;
        }
        if self.path_sessions >= self.recency_sessions {
            return None;
        }
        // **Said without naming one vendor's events, and that is the cheap half of a real
        // finding.** This sentence used to read "`PreToolUse` fires only on a Read/Edit/Write tool
        // call ... through Bash": Claude's event and Claude's tool names, in the one sentence that
        // stops D74's two ratios being read as a comparison. Under Gemini the lane is `BeforeTool`
        // and the tools are `read_file`/`write_file`/`replace`, so the explanation named nothing
        // the reader had, on the instrument D59 retires a feature on.
        //
        // Parameterising it on `&Vendor` was the obvious fix and is the wrong size: `lane_caveat`
        // feeds `Receipt::to_json` and `render_status`, so a vendor would have to be threaded
        // through both and through ten mutation-pinned tests, to name a spelling the reader
        // already knows. The concept is what carries the sentence — a lane that fires only on
        // file tools cannot have the same exposure as one that fires every session — and the
        // concept is true of every vendor, including ones no descriptor has yet been written for.
        Some(format!(
            "the lanes are not directly comparable — recency fired in {} session(s), path in {}. \
             The path lane fires only on a file-tool call while the recency lane fires once per \
             session, so a session that reads its files through a shell raises the first \
             denominator and not the second (D74)",
            self.recency_sessions, self.path_sessions
        ))
    }

    /// The sentence that stops the two lane ratios being read as *data* rather than as one
    /// attribution rule applied to shared evidence. [`Self::cited_both_lanes`] is why.
    ///
    /// **`None` when no cite was ambiguous**, on [`Self::lane_caveat`]'s rule: a caveat printed
    /// unconditionally is one nobody reads by the third time. With zero ties the split is a fact
    /// about the data and needs no defending; with ties it is a choice, and the reader is entitled
    /// to know how much of the answer rests on it.
    ///
    /// Deliberately states the *direction* of the tie-break as well as the count. "11 cites were
    /// ambiguous" still lets a reader assume they were dropped or split evenly; only naming the
    /// lane they went to lets them work out what the other rule would have said.
    ///
    /// **The denominator is the *attributable* cites, not every cite.** An earlier version divided
    /// by `cited + cited_after_file + unprompted`, which put 11 against 20 while the receipt's own
    /// headline said `19 cited` two lines above — two totals for one quantity on one page. An
    /// `unprompted` cite had no injection in its session, so it cannot be a tie and belongs to
    /// neither lane by construction; including it understates the share on a denominator that
    /// cannot contribute to the numerator. Question 1 of the ratio rule, on a caveat written to
    /// answer question 1.
    ///
    /// **And when the ties are enough to flip the ordering, that is the finding rather than the
    /// caveat.** D74's existing sentence says the two lanes had different *exposure*; this says the
    /// split is decided by an attribution convention rather than by observation. Computed rather
    /// than asserted — with few ties the ordering is stable and the reader is told only that a
    /// convention exists, which is all that is then true.
    pub fn tie_note(&self) -> Option<String> {
        if self.cited_both_lanes == 0 {
            return None;
        }
        // The cites a lane could own. `unprompted` is excluded by construction, not by taste.
        let attributable = self.cited + self.cited_after_file;
        let per = |n: usize, d: usize| if d == 0 { 0.0 } else { n as f64 / d as f64 };
        // What the other rule would have said: award every tie to path instead of recency.
        let flipped_recency = per(self.cited - self.cited_both_lanes, self.injected);
        let flipped_path = per(
            self.cited_after_file + self.cited_both_lanes,
            self.injected_file,
        );
        // `>=` on both sides so "equal" counts as the same answer under either rule and does not
        // read as a reversal; the claim is that the *ordering* changes, and a tie in the ordering
        // is not a change.
        let reverses =
            (self.session_ratio() >= self.file_ratio()) != (flipped_recency >= flipped_path);
        let consequence = if reverses {
            " — and awarding them to path instead reverses which lane looks better, so the split \
             cannot answer whether path anchoring beats recency (MEMORY-DESIGN §6) while they \
             dominate"
        } else {
            " — the two ratios are one attribution rule apart, not two independent measurements"
        };
        Some(format!(
            "{} of {} attributable cite(s) were shown by both lanes and are counted under recency \
             — path is credited only with cites for notes recency never showed{} (D74, in the \
             numerator)",
            self.cited_both_lanes, attributable, consequence
        ))
    }

    /// **Whether the window is filling — the state `TooEarly` cannot express** (D95).
    ///
    /// `verdict: too early — needs 30 more session(s)` reads as progress, and prints identically
    /// whether twenty-nine sessions are on their way or none can ever arrive. On this machine the
    /// second is the live case, and D89's rule is exactly this shape one level up: an instrument
    /// that writes nothing on its unhappy path reports a mechanism that *cannot* arrive as one
    /// that is merely early.
    ///
    /// **What makes arrival the right word.** `note_events` is keyed
    /// `(session, kind, scope, slug, event)`, so a session injected before the window opened
    /// writes no row when it is re-injected. Sessions here are resumed rather than started — zero
    /// new transcripts in two days against sixteen active — so the roster counts activity while
    /// the floor can only consume arrivals, and the two had diverged to sixteen against zero
    /// (M24).
    ///
    /// Silent once the floor is met, and silent with no window open, where "arrival" means
    /// nothing. Elapsed time is deliberately not restated: `counting over the window opened 10h
    /// ago` is already printed directly above, and a second duration renderer is the drift
    /// [`counting_window`] documents.
    pub fn arrival_note(&self, window: Option<f64>) -> Option<String> {
        window?;
        if self.sessions >= VERDICT_MIN_SESSIONS {
            return None;
        }
        Some(if self.sessions == 0 {
            format!(
                "! no session has entered this window at all. A session injected before it \
                 opened cannot enter one — re-injection writes no row — so D59's floor of {} is \
                 unreachable here rather than unreached, until a session starts fresh",
                VERDICT_MIN_SESSIONS
            )
        } else {
            format!(
                "{} of {} session(s) have entered this window — the floor counts arrivals, \
                 and a resumed session is not one",
                self.sessions, VERDICT_MIN_SESSIONS
            )
        })
    }
}

/// How far the layer could possibly reach, beside how far it did.
///
/// **`sessions` alone cannot tell a young layer from a narrow one, and D59 reads it as young.**
/// The floor counts sessions that were *injected into*; a session is injected into only if its
/// project has notes it can see — its own scope, a `#topic`, or `@@` (`visible_scopes`). On this
/// machine that gate is severe: measured 2026-09-09 over the window opened 2026-08-29, **49
/// sessions arrived, 13 were in a scope holding any note at all, and 6 were injected into**. The
/// other 36 were sessions in projects the vault has never held a note for.
///
/// So `6 of 30` reads as "one fifth of the way" and is closer to "the floor needs more than twice
/// the in-scope arrivals this machine produced in eleven days". That is D91's shape — a number
/// whose denominator nobody can reach — and question 1 of this project's own ratio rule: one unit
/// of `sessions` is *an injection happened*, while the floor was written imagining *a session
/// began*.
///
/// Reported rather than acted on. It does not change the verdict, because changing what the
/// verdict counts mid-window would rewrite the measurement D87 opened the window to take.
///
/// **And that measurement counted registrations as sessions** (M80). A roster row is written by
/// whatever fires a hook, and on this machine most such rows arrive in pairs within seconds after
/// a `claude` process starts, then never become anything: no turn ends in them, nothing is read,
/// sent, claimed or injected, and they are not seen again. Read on 2026-10-06, they were 66 of
/// the window's 82 rows and 15 of its 17 in scope — which made the layer look as if it were
/// missing sessions it was never offered. [`is_fleeting`] holds them out of both numbers and [`Reach::fleeting`] publishes how
/// many, so the exclusion hides nothing; `browsed` does the same for `recall` (M78).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach {
    /// Sessions that registered since the window opened, less the fleeting ones.
    pub arrived: usize,
    /// Of those, the ones whose project could see at least one injectable note.
    pub in_scope: usize,
    /// Registrations held out of both counts above, because [`is_fleeting`] says nothing about
    /// them was a session.
    pub fleeting: usize,
}

/// How long a registration must have gone unseen before [`is_fleeting`] can call it one.
///
/// **Twice the roster's refresh interval, and the factor is arithmetic rather than taste.**
/// `identity` skips a roster write that would only restate a row younger than
/// [`ROSTER_REFRESH_SECS`](crate::identity::ROSTER_REFRESH_SECS), so `last_seen` cannot say when a
/// session was last *seen* — only when it was last *written*, which lags a touch by up to one
/// interval. A row still within one interval of arriving was therefore not touched at any point
/// two intervals or more after it: a touch then either writes, moving `last_seen` past the first
/// interval, or is skipped because `last_seen` is already within one interval of it, which puts it
/// past the first interval too. That is the strongest claim the columns support, and it is the one
/// the rendered line makes — "seen once" would be false, because a busy first minute writes once.
pub const FLEETING_AFTER_SECS: f64 = 2.0 * crate::identity::ROSTER_REFRESH_SECS;

/// Whether a roster row is a registration rather than a session the layer could have served.
///
/// Three conditions, and each of the two beyond the first closes a way to misfile a real session:
///
/// - **Never written past its first refresh interval** — the condition that does the work, and
///   whose meaning [`FLEETING_AFTER_SECS`] derives. A negative span is a clock that moved
///   backwards between two writes; it is not fleeting, the direction that keeps the old count.
/// - **Old enough for that to be about the past.** A row in its first two minutes has not had the
///   chance to be refreshed, and a session running `amb memory status` as its first act would
///   otherwise exclude itself.
/// - **Never injected into.** A session that was injected entered D59's floor, and one opened and
///   left idle looks exactly like a registration until its next turn — so injection settles it,
///   and the receipt can never call a session it counted something it did not count.
///
/// Pure, so the rule is a truth table rather than a fixture (M27).
pub fn is_fleeting(first_seen: f64, last_seen: f64, now: f64, injected: bool) -> bool {
    !injected
        && now - first_seen >= FLEETING_AFTER_SECS
        && (0.0..crate::identity::ROSTER_REFRESH_SECS).contains(&(last_seen - first_seen))
}

/// Count [`Reach`] over the open window, as of `now`.
///
/// **Scope visibility mirrors `visible_scopes` and the mirroring is the risk**, so it is named:
/// a session sees its own project's notes plus any `#topic` or `@@` note. If that rule ever gains
/// a fourth scope and this query does not, `in_scope` under-reports and the layer looks narrower
/// than it is — the failure this whole struct exists to point at, one level down.
pub fn reach(conn: &Connection, since: f64, now: f64) -> Result<Reach> {
    // **Two queries and the intersection in Rust, rather than one join.** A join would put
    // `agents.project` inside a statement that also names `notes`, and `notes.project` was
    // renamed to `scope` — `no_sql_statement_still_names_the_column_the_note_tables_dropped`
    // cannot tell which table an unqualified column belongs to, and it is right not to guess.
    // Keeping the two apart also puts the `visible_scopes` mirroring in Rust, where it can be
    // read beside the function it mirrors instead of being restated in SQL.
    let kinds = crate::memory::query::injectable_sql();
    let mut stmt = conn
        .prepare(&format!(
            "SELECT DISTINCT scope FROM notes WHERE status = ?1 AND kind IN ({kinds})"
        ))
        .map_err(sql("preparing the scopes query"))?;
    let scopes: std::collections::HashSet<String> = stmt
        .query_map(params![ACTIVE], |r| r.get::<_, String>(0))
        .map_err(sql("reading the scopes with notes"))?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql("reading a scope"))?;
    // A shared scope is visible from every project, so one note in one makes every arrival
    // in-scope. Mirrors `visible_scopes`, which appends `#topic` and `@@` to the project itself.
    let shared = scopes
        .iter()
        .any(|s| s.starts_with(crate::address::TOPIC_SIGIL) || s == crate::address::GLOBAL);

    // Every session either lane has injected into, from its own statement for the reason the
    // scopes query has one: it names a note table, and `agents.project` must not share it.
    let mut stmt = conn
        .prepare("SELECT DISTINCT session FROM note_events WHERE event IN (?1, ?2)")
        .map_err(sql("preparing the injected-sessions query"))?;
    let injected: std::collections::HashSet<String> = stmt
        .query_map(
            params![Source::Session.event(), Source::File.event()],
            |r| r.get::<_, String>(0),
        )
        .map_err(sql("reading the injected sessions"))?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql("reading an injected session"))?;

    let mut stmt = conn
        .prepare("SELECT id, project, first_seen, last_seen FROM agents WHERE first_seen >= ?1")
        .map_err(sql("preparing the arrivals query"))?;
    let arrivals: Vec<(String, String, f64, f64)> = stmt
        .query_map(params![since], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(sql("reading arrivals"))?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql("reading an arrival"))?;

    let (fleeting, sessions): (Vec<_>, Vec<_>) = arrivals
        .into_iter()
        .partition(|(id, _, first, last)| is_fleeting(*first, *last, now, injected.contains(id)));
    Ok(Reach {
        arrived: sessions.len(),
        in_scope: sessions
            .iter()
            .filter(|(_, p, _, _)| shared || scopes.contains(p))
            .count(),
        fleeting: fleeting.len(),
    })
}

impl Reach {
    /// The line printed beneath the arrival note, or `None` when it would say nothing.
    ///
    /// Silent when nothing has arrived — there is no window, or no session has registered — since
    /// a reach of `0 of 0` is an absence rather than a finding, and D89's rule cuts both ways.
    pub fn note(&self) -> Option<String> {
        (self.arrived > 0).then(|| {
            format!(
                "of {} session(s) that arrived, {} were in a scope holding any note \u{2014} the \
                 rest could not have been injected into whatever the corpus said",
                self.arrived, self.in_scope
            )
        })
    }

    /// The population [`Reach::note`]'s two numbers exclude, or `None` when nothing was excluded.
    ///
    /// **Printed whether or not anything arrived**, which is why it is not part of `note`: a
    /// window whose every registration was fleeting is the case where the exclusion explains the
    /// most, and `note` is silent there.
    pub fn fleeting_note(&self) -> Option<String> {
        (self.fleeting > 0).then(|| {
            format!(
                "{} registration(s) are not counted as arrivals \u{2014} none was seen on the \
                 board past its first {:.0} minutes, and none was injected into",
                self.fleeting,
                FLEETING_AFTER_SECS / 60.0
            )
        })
    }
}

/// How many sessions and injections the injection verdict needs before it means anything (D59).
pub const VERDICT_MIN_SESSIONS: usize = 30;
pub const VERDICT_MIN_INJECTED: usize = 50;
/// Which retrieval lane a search used.
///
/// Kept apart because they answer different questions and have different exposure — the same
/// reason `recency_sessions` and `path_sessions` are separate fields (D42, D74). `TEXT` is a
/// query an agent chose to write; `PATH` is `--file`, which the tool suggests; `ACROSS` is the
/// cross-repo differentiator Q10 turns on.
pub const LANE_TEXT: &str = "text";

/// A person typed this search.
///
/// **Named for the same reason the lanes are, and it took longer to earn.** `origin` is free text
/// by design (D131: the labels cannot be enumerated, so the reader asks `= 'session'` rather than
/// excluding a list of machine names). That justifies the *predicate*, not four independent
/// spellings of the word: the migration default, clap's `default_value`, and both reader clauses
/// each carried their own literal. Change one and the buckets go to `(0, 0)`, `terms_note`
/// returns `None` through its empty-bucket arm, and the line D131's whole argument is read off
/// stops printing — with no error, no failing test and no `!` warning. That is this project's
/// signature failure shape, so the word gets a name.
pub const ORIGIN_SESSION: &str = "session";

/// A tool fanned one task out into many searches — devt's bridge, one per task token.
pub const ORIGIN_INTEGRATION: &str = "integration";

/// Someone is testing recall itself, so these queries were picked *because* they should fail.
pub const ORIGIN_PROBE: &str = "probe";
pub const LANE_PATH: &str = "path";
pub const LANE_ACROSS: &str = "across";

/// Which lane a `recall` invocation is recorded under.
///
/// **Extracted from `main.rs`, and it is the sharpest instance of D78 in the file.** The binary is
/// where `Cli`'s parsed flags already are, so a three-way `match (file, across_repos)` grew there
/// naturally and stayed untested — `main.rs` has no tests at all. What made it worth moving is not
/// its size but what it feeds: this value chooses the denominator D89's receipt divides, and Q10's
/// verdict on cross-project memory is read off those numbers. A silently wrong lane here does not
/// break recall; it misfiles the evidence, which this project has already been wrong about three
/// times on this exact question.
///
/// `--across-repos` without `--file` is `TEXT` rather than `ACROSS`, and that is the behaviour
/// rather than an oversight: the flag only re-sorts a path lookup, so counting a plain text search
/// as cross-repo would inflate the differentiator's numerator with searches that never used it
/// (D91's finding, from the other side).
pub fn search_lane(has_file: bool, across_repos: bool) -> &'static str {
    match (has_file, across_repos) {
        (true, true) => LANE_ACROSS,
        (true, false) => LANE_PATH,
        (false, _) => LANE_TEXT,
    }
}

/// One reach for the vault: who asked, through which lane, labelled how, for what.
///
/// **A struct because these four are one fact, not because clippy counted to eight.** Each field
/// was added by a separate finding — `lane` by D91, `origin` when a devt fan-out and a person's
/// question turned out to be the same row, `query` when a 55% miss rate could not be attributed —
/// and every one of them answers *what kind of asking was this*. Passing them positionally next to
/// `found`/`home`/`at`, which describe the answer rather than the question, is what let them drift
/// apart in the first place.
#[derive(Debug, Clone, Copy)]
pub struct Search<'a> {
    /// The session that reached, and the exposure behind `ran`.
    pub session: &'a str,
    /// [`LANE_TEXT`], [`LANE_PATH`] or [`LANE_ACROSS`] — and the only thing that says whether a
    /// term count means anything.
    pub lane: &'a str,
    /// `session`, `integration` or `probe`. Free text; the receipt prints whatever arrives.
    pub origin: &'a str,
    /// The text query, when there was one. `None` on a path lane, `Some("")` for a browse.
    pub query: Option<&'a str>,
}

/// Record that recall ran, and whether it answered.
///
/// **One row per search, never per note.** A search that matched nothing has no note to key on,
/// and that is the reason this is not an `event` in `note_events`: that table's primary key
/// deduplicates per `(session, note, event)`, so a session searching five times would record
/// once. The cost is paid per search, so the denominator rises per search.
pub fn record_search(
    conn: &Connection,
    s: &Search<'_>,
    found: &[IndexedNote],
    home: &str,
    at: f64,
) -> Result<()> {
    let Search {
        session,
        lane,
        origin,
        query,
    } = *s;
    // Counted here rather than at the call site, so every lane answers the cross-repo question
    // the same way and none can forget to.
    let foreign = found.iter().filter(|n| n.id.scope != home).count();
    // **Derived from `lane`, not from whether a query happened to be passed.** `--file` and
    // `--query` are not mutually exclusive on the CLI, and when both are given the path lane wins
    // and the text is never matched against anything. Recording that ignored string's term count
    // would describe a search that did not run — M17's shape, where the fixture reaches a branch
    // the rule was never about. Only `LANE_TEXT` matches terms, so only `LANE_TEXT` has a
    // term count; the other lanes store NULL because they have no query, not because it is
    // unknown.
    let terms = (lane == LANE_TEXT).then(|| term_count(query.unwrap_or("")));
    conn.execute(
        "INSERT INTO searches (session, ts, lane, origin, hits, foreign_hits, terms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            session,
            at,
            lane,
            origin,
            found.len() as i64,
            foreign as i64,
            terms.map(|n| n as i64)
        ],
    )
    .map_err(sql("recording a search"))?;
    Ok(())
}

/// How often recall was reached for, and how often it answered, over one window.
#[derive(Debug, Clone, Default)]
pub struct Searches {
    /// Every *query* in the window. **Times the cost was paid**, not distinct queries.
    ///
    /// **Browses are excluded, and they were not always.** A query-less `recall` returns the
    /// newest rows straight from the index and matches nothing against anything, so it answers
    /// whenever the vault is non-empty. Measured on the real board 2026-09-11: **49 of the 306
    /// `integration` rows were devt's availability probe — `recall --json --limit 1` — and all 49
    /// answered.** A sub-population that cannot miss, sitting inside the numerator of a published
    /// rate.
    ///
    /// [`one_term`](Self::one_term) already said so — *"Browses (0 terms) are excluded — they
    /// always answer, and folding them in would flatter exactly this number"* — and the exclusion
    /// was applied to that one field while `ran`, `answered`, `sessions`, `crossed` and
    /// `by_origin` all kept them. One rule, six readers, one of them guarded: D90's arithmetic,
    /// where counting the renderers is what finds the hole.
    pub ran: usize,
    /// Queries that returned at least one note.
    pub answered: usize,
    /// Query-less `recall` invocations — [`is_browse`]'s population, published rather than hidden.
    ///
    /// **Excluded from every rate above and still counted, because the cost is real.** A browse
    /// spawns a process and reads the index; dropping the row would be a ledger that stops
    /// writing on one path, which is the failure `origin` exists to prevent (D89). What it may
    /// not do is sit in a numerator, because it has no query to succeed or fail at.
    pub browsed: usize,
    /// Sessions that ran a query — the exposure behind `ran`.
    pub sessions: usize,
    /// Searches that returned at least one note from another repository.
    ///
    /// **Q10's differentiator, counted where it fires.** Not `cross_repo_query`, which counts one
    /// undocumented flag while `concerning` — the documented `--file` path — returns foreign
    /// notes without touching it.
    pub crossed: usize,
    /// Notes in a scope a *different* project could ever see — `#topic` or `@@` (D148).
    ///
    /// **The denominator [`crossed`] had no way to name, and without it a zero is a verdict on
    /// nothing.** A scoped search sees `visible_scopes(project)` = its own project, any `#topic`,
    /// and `@@`. So a search returns a foreign note only if a note was *written* to one of those
    /// shared scopes. Measured 2026-09-09: 185 notes, **all** in two project scopes, none shared
    /// — so `0 of 164` was zero by construction, and said nothing whatever about whether
    /// cross-repo memory is worth having.
    ///
    /// This is the third time this number has been misread. `OPEN-QUESTIONS.md` Q10 records two
    /// and D91 records the mechanism: a verdict computed from a surface nobody can reach is a
    /// zero by construction. Publishing the population beside the count is what makes the next
    /// reading possible rather than the next misreading.
    pub shareable: usize,
    /// `(origin, ran, answered)`, one row per origin that actually searched.
    ///
    /// **Stored *and rendered*, because a source label nobody can see is the shape D91 records.**
    /// `query.rs` names this ledger as the condition for adopting FTS5 — *"when the citation
    /// ledger says lexical recall is what is missing"* — and an integration issuing keyword
    /// fan-out is machine traffic that can never cite. Measured within hours of the devt bridge
    /// shipping: 138 searches from one session against 1 each from two others. Without the split,
    /// `ran` answers "how much did the machine sweep" while the page claims "how often did anyone
    /// reach for a note".
    ///
    /// Origins that never searched are dropped rather than padded with a `0/0` row, which is the
    /// same omission `by_force` makes and the same one M23 required an *absence* assertion for.
    pub by_origin: Vec<(String, usize, usize)>,
    /// **Human** text searches carrying exactly one term: `(ran, answered)`.
    ///
    /// **The baseline.** A one-term query is the only kind that cannot be narrowed by a term it
    /// carries, so its miss rate is what "the vault genuinely does not have it" looks like.
    /// Browses (0 terms) are excluded — they always answer, and folding them in would flatter
    /// exactly this number.
    pub one_term: (usize, usize),
    /// **Human** text searches carrying two or more terms: `(ran, answered)`.
    ///
    /// **The population under test.** Before D136 every one of these was additionally exposed to
    /// a contiguous match and none of the `one_term` ones were, so a gap meant the matcher. D136
    /// removed that, and every term is now merely required somewhere — so a gap that *survives*
    /// means strict conjunction is too strict, which is the ranked-retrieval reading `query.rs`
    /// says must come from the ledger before FTS5 is adopted.
    pub multi_term: (usize, usize),
    /// Human text searches from before the column existed, which cannot be placed in either
    /// bucket.
    ///
    /// **Reported rather than folded in.** A row predating the migration has an unknown term
    /// count, and the conservative-default trick that `origin` could use does not work here:
    /// `0` is a browse, which is a real and always-answered event, so backfilling it would
    /// invent evidence (D95). Printing the exposure beside the ratio is question 1 of the ratio
    /// rule — the reader is told how much of the window the comparison could not see.
    pub terms_unrecorded: usize,
}

impl Searches {
    /// The sentence that stops `unprompted: 0` being read as a verdict on its own.
    ///
    /// **`0 · 0` and `0 · 12` are opposite findings and used to print identically.** D59 retires
    /// the injection layer partly on "nothing ever reached for unprompted"; a session that never
    /// searched and a session whose every search missed are the same zero without this line.
    pub fn note(&self, unprompted: usize) -> String {
        match (self.ran, self.answered, unprompted) {
            (0, _, _) => "  recall: never run in this window — an unprompted zero says nothing yet"
                .to_string(),
            (ran, 0, _) => format!(
                "  recall: run {ran} time(s) across {} session(s), answered none — \
                 retrieval is failing, not unwanted",
                self.sessions
            ),
            (ran, ans, 0) => format!(
                "  recall: run {ran} time(s) across {} session(s), {ans} answered — \
                 notes were found and none was cited",
                self.sessions
            ),
            (ran, ans, _) => format!(
                "  recall: run {ran} time(s) across {} session(s), {ans} answered",
                self.sessions
            ),
        }
    }

    /// What the counts above leave out, printed only when something was left out.
    ///
    /// **The excluded population named on the page, not merely removed from the arithmetic.**
    /// Silently dropping 49 of 355 rows would fix the rate and leave a reader unable to tell a
    /// board nobody browses from one where the exclusion is doing heavy lifting — and the same
    /// reader is being asked to decide FTS5 off these numbers. D148's precedent is that an
    /// instrument publishes its own reach rather than quietly improving.
    pub fn browse_note(&self) -> Option<String> {
        (self.browsed > 0).then(|| {
            format!(
                "  {} query-less browse(s) are excluded from every count above \u{2014} a `recall` \
                 with no query returns the newest rows and matches nothing against anything, so it \
                 answers whenever the vault is not empty and has no rate to contribute to",
                self.browsed
            )
        })
    }

    /// The split by who asked, printed only when more than one kind of caller searched.
    ///
    /// **A machine sweep and a person's question are the same row without this, and `query.rs`
    /// names this ledger as the condition for adopting FTS5.** So the line exists to stop `ran`
    /// being read as demand when it is mostly fan-out: the devt bridge issues one search per task
    /// token, and none of that traffic can cite anything.
    ///
    /// **Silent on a single-origin board, deliberately.** A constant `session 140/62 · 100%` row
    /// on every board that has no integration is noise that trains a reader to skip the paragraph
    /// the real split appears in — the same argument `write.rs` makes for not printing
    /// `0 value(s) redacted`. The empty case is asserted, because a filter whose job is an
    /// omission needs an absence test (M23).
    pub fn origin_note(&self) -> Option<String> {
        if self.by_origin.len() < 2 {
            return None;
        }
        let parts: Vec<String> = self
            .by_origin
            .iter()
            .map(|(o, ran, ans)| format!("{o} {ans}/{ran}"))
            .collect();
        Some(format!(
            "  by origin: {} — machine fan-out cannot cite, so it raises `ran` and never `answered`'s meaning",
            parts.join(" · ")
        ))
    }

    /// Whether a multi-term query misses more often than a single-term one, or nothing.
    ///
    /// **This is the line the FTS5 decision is supposed to be read off, so it refuses to print a
    /// comparison it cannot make** — and what the difference *means* changed under it. Until D136
    /// `search` folded the query into ONE needle, so a several-term query failed additionally
    /// whenever its words were present but not adjacent, and this line named adjacency as the
    /// difference. D136 removed that failure. A several-term query now fails only when the vault
    /// lacks the *combination*, which is a claim about the corpus rather than about the matcher.
    ///
    /// **So a gap that survives D136 is the FTS5 trigger rather than a matcher bug.** If several
    /// still answers far less often than one now that every term is merely required somewhere,
    /// strict conjunction is what is too strict — and the answer is ranked retrieval, which is
    /// exactly what D88 defers FTS5 pending this line saying so.
    ///
    /// **The two populations are separated by the column itself, and that was checked rather than
    /// assumed.** Every row written before D136 carries `terms IS NULL` — 163 of 163 at the
    /// moment it shipped — so no pre-D136 search can enter either bucket, and `terms_unrecorded`
    /// publishes how many were excluded. Mixing them would be question 1 of the ratio rule: one
    /// unit of the old denominator is a query exposed to adjacency, one unit of the new is a
    /// query exposed only to conjunction.
    ///
    /// **Silent unless both buckets have a row**, and spelled as a pattern rather than
    /// `ran > 0` on purpose. `status.rs` scored 52/92 under mutation and thirty-seven of its
    /// forty survivors sat on exactly this kind of render guard, ten of them the literal
    /// `x > 0` -> `x >= 0`. A `0` in a pattern has no such relaxation — every edit to it changes
    /// what renders, so any presence test kills the mutant.
    ///
    /// One bucket alone is not a weak comparison, it is no comparison: a window in which nobody
    /// typed a multi-word query says nothing about multi-word queries. `terms_unrecorded` rides
    /// along because a ratio published without its exposure is question 1 of the ratio rule, and
    /// rows from before the column exist in numbers that dwarf it for the first window.
    pub fn terms_note(&self) -> Option<String> {
        let ((one_ran, one_ans), (many_ran, many_ans)) = (self.one_term, self.multi_term);
        match (one_ran, many_ran) {
            (0, _) | (_, 0) => None,
            _ => {
                let unseen = match self.terms_unrecorded {
                    0 => String::new(),
                    n => format!(" · {n} predate(s) the column and are not counted"),
                };
                Some(format!(
                    "  by terms (asked by a person): one {one_ans}/{one_ran} · several \
                     {many_ans}/{many_ran} — every term must appear somewhere, so a several-term \
                     miss is now the vault lacking the combination, not the words being \
                     apart{unseen}"
                ))
            }
        }
    }
}

impl Searches {
    /// What Q10 actually asks, from the number that answers it.
    ///
    /// **The verdict moved off the flag and onto the event.** `status` used to print
    /// "cross-repo query run 0 time(s) — if that holds, the differentiator is dead weight" from
    /// `cross_repo_query`, which only `recall --file --across-repos` bumps. That flag is in no
    /// README, no primer and no banner, and `across_repos` merely re-sorts `concerning` — so the
    /// capability fired through the documented path and the counter never saw it. A zero from a
    /// mechanism nobody can reach is D58's shape, and reading it as a verdict is the mistake
    /// `OPEN-QUESTIONS.md` has already recorded twice on this exact question.
    pub fn crossed_note(&self) -> String {
        match (self.ran, self.crossed) {
            (0, _) => "  cross-repo: no search to observe yet".to_string(),
            // **Zero with nothing shareable is not a result** (D148). Saying so is the whole
            // difference between "the mechanism was tried and did not pay" and "the mechanism has
            // never been given anything to carry", and those have opposite remedies.
            (ran, 0) if self.shareable == 0 => format!(
                "  cross-repo: 0 of {ran} search(es) returned a foreign note, and no note is in a \
                 shared scope (`#topic` or `@@`) for one to have found \u{2014} zero by \
                 construction, not a verdict"
            ),
            (ran, 0) => format!(
                "  cross-repo: 0 of {ran} search(es) returned a note from another repository, \
                 against {} note(s) in a shared scope",
                self.shareable
            ),
            (ran, c) => format!(
                "  cross-repo: {c} of {ran} search(es) returned a note from another repository"
            ),
        }
    }
}

/// Count searches over the same window the receipt uses.
pub fn searches(conn: &Connection, since: Option<f64>) -> Result<Searches> {
    let floor = since.unwrap_or(0.0);
    let one = |q: &str| -> Result<usize> {
        conn.query_row(q, params![floor], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .map_err(sql("counting searches"))
    };
    // One definition, negated at four call sites, so `ran + browsed` is the ledger by
    // construction rather than by two predicates agreeing. The `ORIGIN_SESSION` docstring above
    // records what four independent spellings of one word cost the last time.
    let browse = is_browse();
    Ok(Searches {
        ran: one(&format!(
            "SELECT count(*) FROM searches WHERE ts >= ?1 AND NOT ({browse})"
        ))?,
        answered: one(&format!(
            "SELECT count(*) FROM searches WHERE hits > 0 AND ts >= ?1 AND NOT ({browse})"
        ))?,
        browsed: one(&format!(
            "SELECT count(*) FROM searches WHERE ts >= ?1 AND ({browse})"
        ))?,
        sessions: one(&format!(
            "SELECT count(DISTINCT session) FROM searches WHERE ts >= ?1 AND NOT ({browse})"
        ))?,
        crossed: one(&format!(
            "SELECT count(*) FROM searches WHERE foreign_hits > 0 AND ts >= ?1 AND NOT ({browse})"
        ))?,
        // Over the whole vault, not the window: a note written last month is still available to
        // be returned today, so windowing this would understate the opportunity.
        shareable: conn
            .query_row(
                "SELECT count(*) FROM notes WHERE scope LIKE '#%' OR scope = '@@'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n as usize)
            .map_err(sql("counting shareable-scope notes"))?,
        by_origin: {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT origin, count(*), sum(hits > 0) FROM searches
                      WHERE ts >= ?1 AND NOT ({browse}) GROUP BY origin ORDER BY count(*) DESC"
                ))
                .map_err(sql("counting searches by origin"))?;
            let rows = stmt
                .query_map(params![floor], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)? as usize,
                        r.get::<_, i64>(2)? as usize,
                    ))
                })
                .map_err(sql("counting searches by origin"))?;
            rows.flatten().collect()
        },
        // Bucketed in SQL rather than in Rust because the NULL rows must be *excluded* rather
        // than swept into a default — `sum(terms >= 2)` over a NULL returns NULL, not 0, and a
        // silent coalesce is how the fabricated-evidence failure gets back in.
        one_term: bucket(conn, floor, "terms = 1")?,
        multi_term: bucket(conn, floor, "terms >= 2")?,
        // **Through `bucket`, because "which rows are a person's" must have exactly one
        // definition.** `terms IS NULL` is a term-count predicate like any other, and this number
        // is printed *beside* the ratios as their exposure — so if the two definitions of the
        // human population ever drift, the exposure would describe rows the ratio was not drawn
        // from, which is the question-1 failure D131 exists to prevent. The near-miss is already
        // on record: 4aa03fb had to add `origin = 'session'` in two places and M9 survived the
        // first attempt at the second one. `answered` is meaningless for unclassified rows and is
        // discarded.
        terms_unrecorded: bucket(conn, floor, "terms IS NULL")?.0,
    })
}

/// The SQL predicate for "this row carries no query", held in one place.
///
/// **`IS 0`, not `= 0`, and the difference is the whole correctness of this function.** A path or
/// `across` row stores `terms` as NULL because it has no query to count, so `terms = 0` evaluates
/// to NULL for it, `NOT (lane = 'text' AND NULL)` is NULL, and SQLite's `WHERE` drops a NULL row
/// exactly as it drops a false one. Spelled with `=`, the browse exclusion would have silently
/// deleted every path-lane search from `ran`, `sessions` and `crossed` — a filter written to
/// remove 49 rows removing several hundred instead, in the direction nothing would flag. SQLite's
/// `IS` is NULL-safe equality and gives false there, which is the answer wanted.
///
/// The `lane` term is not redundant with it. NULL-safety keeps path rows out of the browse
/// bucket; naming the lane keeps the definition true to what it claims rather than true by
/// coincidence — the distinction D51 was written about.
fn is_browse() -> String {
    format!("lane = '{LANE_TEXT}' AND terms IS 0")
}

/// `(ran, answered)` for the **human** text searches matching one term-count predicate.
///
/// **Restricted to [`LANE_TEXT`] at the source.** A `path` or `across` search has no query, so it
/// is not a smaller number in these buckets — it is outside the question entirely, and letting it
/// through would make the denominator "searches" while the claim beside it is about "queries".
///
/// **And restricted to `session`, which is the harder half.** The two buckets are only comparable
/// if they draw from the same population, and machine callers do not choose query shapes the way
/// a person does: devt's bridge tokenises a task and issues *one search per token*, so every row
/// it writes is single-term by construction. Left in, it would pack the one-term bucket with
/// traffic of its own shape while the several-term bucket stayed purely human — two ratios over
/// different populations printed as a comparison, which is question 1 of the ratio rule arriving
/// inside the instrument built to answer it. `probe` is excluded by the same clause and for a
/// sharper reason: a session testing whether the matcher is broken picks queries it *expects* to
/// fail.
///
/// Spelled as `= 'session'` rather than as a NOT-IN list of machine labels, because `origin` is
/// free text and cannot be enumerated. That also keeps the conservative direction the column was
/// designed with: an integration that forgets to label itself is counted as a person.
fn bucket(conn: &Connection, floor: f64, pred: &str) -> Result<(usize, usize)> {
    conn.query_row(
        &format!(
            "SELECT count(*), coalesce(sum(hits > 0), 0) FROM searches
              WHERE ts >= ?1 AND lane = '{LANE_TEXT}' AND origin = '{ORIGIN_SESSION}' AND {pred}"
        ),
        params![floor],
        |r| Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)? as usize)),
    )
    .map_err(sql("counting searches by term count"))
}

/// Below this cited ratio, with nothing ever reached for unprompted, the layer is withdrawn (D59).
pub const VERDICT_FLOOR: f64 = 0.10;

/// D59's verdict on whether injection is earning its permanent tax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Not enough sessions or injections yet. Carries what is still needed, so the condition is
    /// visible *before* it can fire rather than only when it does.
    TooEarly { sessions: usize, injected: usize },
    /// The sample is there and injection is converting.
    Earning,
    /// The sample is there, almost nothing is cited, and nothing is ever reached for unprompted.
    Withdraw,
    /// Poor conversion, but notes *are* reached for unprompted — a retrieval problem, not a
    /// worthless corpus. Explicitly not a withdrawal, because the two have different fixes.
    RetrievalSuspect,
    /// **The memory hooks are not installed, so there is no verdict to give.** Every other arm
    /// reads a ratio as evidence about the corpus; this one refuses to, because the ratio is not
    /// about the corpus at all. Carries the missing events so the reader is told what to fix
    /// rather than only that something is wrong.
    NotRunning { missing: Vec<String> },
}

impl Verdict {
    /// A stable token for `--json`. **The machine surface must be able to reach this**: `--json`
    /// is what an agent is told to use, and a consumer that gets counts without a verdict computes
    /// its own ratio and makes D59's mistake unaided. The text surface was corrected first and
    /// this one was left behind for a commit, which is the same asymmetry in miniature.
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::TooEarly { .. } => "too_early",
            Verdict::Earning => "earning",
            Verdict::Withdraw => "withdraw",
            Verdict::RetrievalSuspect => "retrieval_suspect",
            Verdict::NotRunning { .. } => "not_running",
        }
    }
}

impl Receipt {
    /// D59's standing verdict on the injection layer itself.
    ///
    /// **Evaluated rather than merely written down.** D54 recorded a withdrawal condition that
    /// nothing could check, and D58 named that shape; a condition stated in prose and computed
    /// nowhere would be the next instance of it.
    pub fn verdict(&self, hooks: &crate::hooks::HookState) -> Verdict {
        // **Asked before the numbers, because the numbers cannot answer it.** A flat zero means
        // "the corpus is not worth injecting" only if injection ran. When it did not, the same
        // zero means nothing, and the arms below would read it as the strongest possible
        // evidence for withdrawal. `Unknown` is deliberately allowed through to the numeric arms
        // rather than blocking them: an unreadable settings file is not proof the layer is off,
        // and refusing every verdict on that basis would be its own kind of wrong.
        if let crate::hooks::HookState::Incomplete { missing, .. } = hooks {
            return Verdict::NotRunning {
                missing: missing.clone(),
            };
        }
        let injected = self.injected + self.injected_file;
        if self.sessions < VERDICT_MIN_SESSIONS || injected < VERDICT_MIN_INJECTED {
            return Verdict::TooEarly {
                sessions: VERDICT_MIN_SESSIONS.saturating_sub(self.sessions),
                injected: VERDICT_MIN_INJECTED.saturating_sub(injected),
            };
        }
        if self.ratio() >= VERDICT_FLOOR {
            return Verdict::Earning;
        }
        // The distinction that keeps this from firing on the wrong fault: a note reached for
        // without being shown is wanted, and a low ratio beside it means retrieval is putting the
        // wrong ones forward — which is fixed, not withdrawn.
        if self.unprompted > 0 {
            Verdict::RetrievalSuspect
        } else {
            Verdict::Withdraw
        }
    }

    /// **Phase 1's receipt**: of everything put in front of a session, how much was used.
    ///
    /// Both paths, because both are injected — the earlier version divided only by the
    /// `SessionStart` count while `PreToolUse` was thought unverified, which understated the
    /// denominator and flattered the result.
    pub fn ratio(&self) -> f64 {
        Self::div(
            self.cited + self.cited_after_file,
            self.injected + self.injected_file,
        )
    }

    /// Recency-retrieved notes only.
    pub fn session_ratio(&self) -> f64 {
        Self::div(self.cited, self.injected)
    }

    /// Path-retrieved notes only.
    ///
    /// **Not comparable with [`session_ratio`](Self::session_ratio) without also reading
    /// [`path_sessions`](Self::path_sessions).** An earlier comment here called the two together
    /// "the retrieval comparison"; they are the two halves of it, and the third thing needed to
    /// make it a comparison is how often each lane was exposed at all (D74).
    pub fn file_ratio(&self) -> f64 {
        Self::div(self.cited_after_file, self.injected_file)
    }

    fn div(num: usize, den: usize) -> f64 {
        if den == 0 {
            0.0
        } else {
            num as f64 / den as f64
        }
    }

    /// **Takes the window because the caveats do**, so a surface cannot emit one and omit the
    /// other by construction. `arrival_note` was added to the human path and not to this one —
    /// D87's exact defect, on the other half of the same command, committed by the session that
    /// had just read D87 (M26).
    pub fn to_json(&self, window: Option<f64>) -> serde_json::Value {
        serde_json::json!({
            "ratio": self.ratio(),
            "injected": self.injected,
            "cited": self.cited,
            "session_ratio": self.session_ratio(),
            "injected_file": self.injected_file,
            "cited_after_file": self.cited_after_file,
            "file_ratio": self.file_ratio(),
            "unprompted_cites": self.unprompted,
            "by_force": self.by_force.iter()
                .map(|(f, i, c)| serde_json::json!({"force": f, "injected": i, "cited": c}))
                .collect::<Vec<_>>(),
            "sessions": self.sessions,
            // Both surfaces answer the same question or neither does — D69's correction, applied
            // here in the same commit rather than a follow-up.
            "recency_sessions": self.recency_sessions,
            "path_sessions": self.path_sessions,
            "cited_both_lanes": self.cited_both_lanes,
            "lane_caveat": self.lane_caveat(),
            "tie_note": self.tie_note(),
            "arrival_note": self.arrival_note(window),
        })
    }
}

/// D59's window: the injection layer's measurement, the one whose floor retires a feature.
pub const INJECTION_WINDOW: &str = "injection";

/// What opening a window did. **Three outcomes, not a bool**, because "already open" and "opened"
/// must not print the same sentence — a measurement silently restarted is a measurement lost, and
/// this is the surface where that would happen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowChange {
    Opened,
    AlreadyOpen(f64),
    /// **Only `from` travels.** `to` is the `at` the caller just passed in, and nothing read it —
    /// the value a caller cannot already compute is the start it is discarding.
    Reopened {
        from: f64,
    },
}

/// When a named window opened, or `None` if it never has.
///
/// `None` means *all time* to [`receipt`], which is the honest reading: before anyone starts a
/// measurement there is no window, and pretending otherwise would date one from the board's
/// creation.
pub fn window_start(conn: &Connection, name: &str) -> Result<Option<f64>> {
    conn.query_row(
        "SELECT opened_at FROM measurement_window WHERE name = ?1",
        params![name],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql("reading the measurement window"))
}

/// Start a window, or say why it did not start.
///
/// **Reopening is possible and never accidental.** A window that could be silently reset would
/// let a bad run be retried until it read well, which is the failure the receipt exists to
/// prevent; a window that could never be reset would strand the measurement the first time the
/// instrument needed fixing — which is exactly the position D86 left this one in.
pub fn window_open(conn: &Connection, name: &str, at: f64, reopen: bool) -> Result<WindowChange> {
    if let Some(from) = window_start(conn, name)? {
        if !reopen {
            return Ok(WindowChange::AlreadyOpen(from));
        }
        conn.execute(
            "UPDATE measurement_window SET opened_at = ?2 WHERE name = ?1",
            params![name, at],
        )
        .map_err(sql("reopening the measurement window"))?;
        return Ok(WindowChange::Reopened { from });
    }
    conn.execute(
        "INSERT INTO measurement_window (name, opened_at) VALUES (?1, ?2)",
        params![name, at],
    )
    .map_err(sql("opening the measurement window"))?;
    Ok(WindowChange::Opened)
}

/// Which corpus `amb memory status` counts over, and the phrase that says so.
///
/// **Pure, and in the library, because this is the decision D87 turns on** — and because a
/// four-line `match` on a hook-adjacent argument is precisely the thing D78 found had drifted
/// into `main.rs` three times and gone untested each time. If the last arm silently became
/// `None`, every printed ratio would quietly revert to all-time and no test would notice; that
/// is the failure D87 exists to end, so it is guarded rather than merely written correctly.
///
/// Precedence is explicit-beats-default: `--days` is someone asking a different question and
/// wins, `--all-time` says so outright, and otherwise the open window decides. No window means
/// all time, which is the honest reading rather than a date invented from the board's creation.
pub fn counting_window(
    days: Option<u32>,
    all_time: bool,
    open: Option<f64>,
    now: f64,
) -> (Option<f64>, String) {
    match (days, all_time) {
        (Some(d), _) => (
            Some(now - f64::from(d) * 86_400.0),
            format!("the last {d} day(s)"),
        ),
        (None, true) => (None, "all time — every event on the board".to_string()),
        (None, false) => match open {
            Some(w) => (
                Some(w),
                // `age`, not `duration::humanise`: every other memory-surface timestamp —
                // `amb memory recall`, `IndexedNote::to_json` — renders through `age`, and the
                // two disagree at both ends ("just now" vs "0s ago", "1y ago" vs "400d ago").
                format!("the window opened {}", age(w, now)),
            ),
            None => (
                None,
                "all time — no measurement window is open; `amb memory window --open` starts one"
                    .to_string(),
            ),
        },
    }
}

/// The receipt over a window, or over all time when `since` is `None`.
pub fn receipt(conn: &Connection, since: Option<f64>) -> Result<Receipt> {
    let floor = since.unwrap_or(0.0);
    let one = |q: &str| -> Result<usize> {
        let n: i64 = conn
            .query_row(q, params![floor], |r| r.get(0))
            .map_err(sql("computing the receipt"))?;
        Ok(n as usize)
    };
    // One shape, four times: "a cite whose session also has an <event> row for the same note".
    // Written out rather than parameterised because the event name is the only thing that varies
    // and a reader should be able to see which count is which without following a substitution.
    let cited_with = |event: &str, exclude: Option<&str>| -> Result<usize> {
        let extra = exclude.map_or(String::new(), |e| {
            format!(
                " AND NOT EXISTS (SELECT 1 FROM note_events x WHERE x.event = '{e}'
                    AND x.session = c.session AND x.kind = c.kind
                    AND x.scope = c.scope AND x.slug = c.slug)"
            )
        });
        let q = format!(
            "SELECT count(*) FROM note_events c
              WHERE c.event = 'cited' AND c.ts >= ?1
                AND EXISTS (SELECT 1 FROM note_events i WHERE i.event = '{event}'
                     AND i.session = c.session AND i.kind = c.kind
                     AND i.scope = c.scope AND i.slug = c.slug){extra}"
        );
        one(&q)
    };

    // Hoisted because `cited_both_lanes` is the difference between these two, and computing it inline
    // would run the second query twice and let a later edit change one spelling and not the other.
    let path_any = cited_with("injected_file", None)?;
    let path_exclusive = cited_with("injected_file", Some("injected"))?;

    Ok(Receipt {
        injected: one("SELECT count(*) FROM note_events WHERE event = 'injected' AND ts >= ?1")?,
        // A cite only counts toward the ratio when the same session was shown the note. Anything
        // else answers a different question, and mixing them would let the numerator exceed the
        // denominator.
        cited: cited_with("injected", None)?,
        injected_file: one(
            "SELECT count(*) FROM note_events WHERE event = 'injected_file' AND ts >= ?1",
        )?,
        cited_after_file: path_exclusive,
        // The ties the line above excludes, derived through the *same* closure so the two can
        // never drift apart: `path_any` is "cited and shown by path", `path_exclusive` is "…and
        // not also by recency", and the difference is exactly what the tie-break awarded to
        // recency (D74, numerator side).
        cited_both_lanes: path_any - path_exclusive,
        unprompted: one("SELECT count(*) FROM note_events c
              WHERE c.event = 'cited' AND c.ts >= ?1
                AND NOT EXISTS (SELECT 1 FROM note_events i
                                 WHERE i.event IN ('injected', 'injected_file')
                                   AND i.session = c.session AND i.kind = c.kind
                                   AND i.scope = c.scope AND i.slug = c.slug)")?,
        sessions: one("SELECT count(DISTINCT session) FROM note_events WHERE ts >= ?1")?,
        recency_sessions: one("SELECT count(DISTINCT session) FROM note_events
              WHERE event = 'injected' AND ts >= ?1")?,
        path_sessions: one("SELECT count(DISTINCT session) FROM note_events
              WHERE event = 'injected_file' AND ts >= ?1")?,
        by_force: {
            let mut v = Vec::new();
            for f in FORCES {
                let injected = one(&format!(
                    "SELECT count(*) FROM note_events WHERE ts >= ?1 AND force = '{f}'
                       AND event IN ('injected', 'injected_file')"
                ))?;
                let cited = one(&format!(
                    "SELECT count(*) FROM note_events c WHERE c.ts >= ?1 AND c.force = '{f}'
                       AND c.event = 'cited'
                       AND EXISTS (SELECT 1 FROM note_events i
                                    WHERE i.event IN ('injected', 'injected_file')
                                      AND i.session = c.session AND i.kind = c.kind
                                      AND i.scope = c.scope AND i.slug = c.slug)"
                ))?;
                if injected > 0 || cited > 0 {
                    v.push((f.to_string(), injected, cited));
                }
            }
            v
        },
    })
}

/// `amb memory window`'s report, with no flags.
///
/// **The absent-window sentence is long on purpose.** "No window is open" and "the window opened
/// 3d ago" have opposite consequences for every ratio `status` prints, and the reader who most
/// needs telling is the one who never opened one — so the no-window case says what `status` is
/// actually counting, not merely that a row is missing (D87).
pub fn render_window_report(opened: Option<f64>, at: f64) -> String {
    match opened {
        Some(w) => format!(
            "the injection window opened {} — `amb memory status` counts from there\n",
            age(w, at)
        ),
        None => "no injection window is open. `amb memory status` counts every event on the \
                 board, which includes anything recorded before the layer was in the shape you \
                 mean to measure. `--open` starts one from now\n"
            .into(),
    }
}

/// The report as JSON — the same two facts as [`render_window_report`], beside it because one
/// command's two formats drift when they live in two files (M26; `WindowChange::to_json` below
/// is the same rule for the `--open` arm).
pub fn window_report_json(opened: Option<f64>) -> serde_json::Value {
    serde_json::json!({ "open": opened.is_some(), "since": opened })
}

/// What [`window_open`] did, as text.
///
/// **`AlreadyOpen` must not read like `Opened`, and that is the whole reason the enum has three
/// variants.** A window that resets by re-running the command is one that can be retried until it
/// reads well; the refusal is the feature, and `--reopen` is the deliberate spelling (D87).
pub fn render_window_change(change: &WindowChange, at: f64) -> String {
    match change {
        WindowChange::Opened => {
            "injection window opened. D59's floor now reads only events from now on\n".into()
        }
        WindowChange::AlreadyOpen(w) => format!(
            "already open, {} — nothing changed. `--reopen` restarts it and discards what it \
             has measured\n",
            age(*w, at)
        ),
        WindowChange::Reopened { from } => format!(
            "injection window restarted. Its previous start was {}, and everything it had \
             measured is discarded\n",
            age(*from, at)
        ),
    }
}

impl WindowChange {
    /// The change as JSON. `changed` is D87's distinction surviving the format — `AlreadyOpen`
    /// must not read like `Opened` here any more than it may in prose. Beside the prose
    /// renderer, because `Counts::to_json` above carries M26: the last time one command's two
    /// formats were maintained in two places, the human path was updated and this one was not.
    pub fn to_json(&self) -> serde_json::Value {
        let (changed, previous) = match self {
            WindowChange::Opened => (true, None),
            WindowChange::AlreadyOpen(w) => (false, Some(*w)),
            WindowChange::Reopened { from } => (true, Some(*from)),
        };
        serde_json::json!({ "open": true, "changed": changed, "previous_start": previous })
    }
}

#[cfg(test)]
mod tests {

    /// The lane a search is filed under decides which denominator D89's receipt divides, and Q10
    /// is read off those numbers — so this is a truth table, not a spot check. The `(false, true)`
    /// row is the one worth having: `--across-repos` without `--file` only re-sorts a path lookup,
    /// so counting it as cross-repo would inflate the differentiator with searches that never used
    /// it. Delete that row's distinction and the flag D91 was written about starts lying again.
    #[test]
    fn the_lane_a_search_is_recorded_under_follows_the_flags_that_actually_change_it() {
        use super::{LANE_ACROSS, LANE_PATH, LANE_TEXT, search_lane};
        assert_eq!(search_lane(true, true), LANE_ACROSS);
        assert_eq!(search_lane(true, false), LANE_PATH);
        assert_eq!(
            search_lane(false, true),
            LANE_TEXT,
            "--across-repos without --file re-sorts nothing, so it is not a cross-repo search"
        );
        assert_eq!(search_lane(false, false), LANE_TEXT);
    }

    use super::*;

    /// All three window outcomes stay distinct in JSON — D87's rule surviving the format.
    ///
    /// A truth table with presence rows (M27): `changed` is what separates `Opened` from
    /// `AlreadyOpen`, and `previous_start` is what makes `Reopened` accountable for what it
    /// discarded.
    #[test]
    fn every_window_change_is_distinct_in_json() {
        let opened = WindowChange::Opened.to_json();
        assert_eq!(opened["changed"], serde_json::Value::Bool(true), "{opened}");
        assert!(opened["previous_start"].is_null(), "{opened}");

        let already = WindowChange::AlreadyOpen(7.0).to_json();
        assert_eq!(
            already["changed"],
            serde_json::Value::Bool(false),
            "{already}"
        );
        assert_eq!(already["previous_start"], 7.0, "{already}");

        let reopened = WindowChange::Reopened { from: 3.0 }.to_json();
        assert_eq!(
            reopened["changed"],
            serde_json::Value::Bool(true),
            "{reopened}"
        );
        assert_eq!(
            reopened["previous_start"], 3.0,
            "what a reopen discarded must be visible: {reopened}"
        );
    }

    /// Open and absent stay distinct in the report's JSON, with a presence row each (M27).
    #[test]
    fn the_report_json_says_open_and_since_in_both_directions() {
        let closed = window_report_json(None);
        assert_eq!(closed["open"], serde_json::Value::Bool(false), "{closed}");
        assert!(closed["since"].is_null(), "{closed}");

        let open = window_report_json(Some(12.5));
        assert_eq!(open["open"], serde_json::Value::Bool(true), "{open}");
        assert_eq!(open["since"], 12.5, "{open}");
    }

    /// **"No window is open" must say what `status` is therefore counting.**
    ///
    /// D87's whole finding is that the default counted everything — including a hand-run probe
    /// that was 14% of the denominator. The reader who most needs telling is the one who never
    /// opened a window, and to them a bare "none" is not an answer.
    #[test]
    fn no_open_window_says_what_status_is_counting_instead() {
        let none = render_window_report(None, 1000.0);
        crate::assert_rendered_shape("render_window_report", &none);
        assert!(none.contains("no injection window is open"), "{none}");
        assert!(
            none.contains("counts every event on the board"),
            "the consequence, not just the state: {none}"
        );
        assert!(
            none.contains("--open"),
            "and the command that fixes it: {none}"
        );

        let open = render_window_report(Some(0.0), 1000.0);
        assert!(open.contains("the injection window opened"), "{open}");
        assert!(!open.contains("--open"), "nothing to fix: {open}");
    }

    /// **`AlreadyOpen` must not read like `Opened`.**
    ///
    /// This is the reason the enum has three variants rather than a bool. A window that resets by
    /// re-running the command is one that can be retried until it reads well; collapsing these
    /// two sentences would make the refusal invisible while leaving it in force, which is worse
    /// than removing it.
    #[test]
    fn opening_a_window_that_is_already_open_refuses_in_words_that_cannot_be_misread() {
        let opened = render_window_change(&WindowChange::Opened, 1000.0);
        crate::assert_rendered_shape("render_window_change", &opened);
        let already = render_window_change(&WindowChange::AlreadyOpen(0.0), 1000.0);
        assert_ne!(opened, already);
        assert!(opened.contains("injection window opened"), "{opened}");
        assert!(already.contains("nothing changed"), "{already}");
        assert!(
            !already.contains("injection window opened"),
            "it must not claim to have done the thing it refused: {already}"
        );
        assert!(
            already.contains("--reopen"),
            "and it names the deliberate spelling: {already}"
        );
    }

    /// A restart says what it destroyed. The previous start is the one thing the caller cannot
    /// recover afterwards, so it travels in the variant and is printed.
    #[test]
    fn a_restart_names_the_start_it_discarded() {
        let out = render_window_change(&WindowChange::Reopened { from: 0.0 }, 1000.0);
        assert!(out.contains("restarted"), "{out}");
        assert!(out.contains("discarded"), "{out}");
        assert!(
            out.contains(&age(0.0, 1000.0)),
            "and dates what it discarded: {out}"
        );
    }

    /// A migrated board on disk. `open_at` runs the ladder, which is what puts
    /// `measurement_window` there — an in-memory `Connection` would have no schema at all.
    fn board() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = crate::db::open_at(&dir.path().join("board.db")).expect("open");
        (dir, conn)
    }

    /// A note a search can be said to have found, in `scope`.
    ///
    /// One builder rather than three: this was `hit()`, a closure named `note` further down that
    /// was field-for-field identical to it, and a struct-update expression for the foreign case.
    fn note(scope: &str) -> IndexedNote {
        IndexedNote {
            id: NoteId::observation(scope, "a-slug"),
            title: "t".into(),
            status: ACTIVE.into(),
            created: 0.0,
            vault_path: "p.md".into(),
            excerpt: None,
            paths: Vec::new(),
            force: ADVICE.into(),
        }
    }

    /// Record one search, so a fixture is a line rather than a twelve-line literal.
    ///
    /// `Search` gained its fourth field in this change and its own docs say each one arrived from
    /// a separate finding, so a fifth is likely. Written out at every call site, that edit is
    /// eleven places in this file — which is how the two byte-identical closures this replaces
    /// came to exist in the first place.
    fn recorded(
        conn: &Connection,
        lane: &str,
        origin: &str,
        query: Option<&str>,
        found: &[IndexedNote],
        at: f64,
    ) {
        super::record_search(
            conn,
            &Search {
                session: "s",
                lane,
                origin,
                query,
            },
            found,
            "nest",
            at,
        )
        .expect("recorded");
    }

    /// The local-scope note, which is what most fixtures want.
    fn hit() -> IndexedNote {
        note("nest")
    }

    /// **The comparison renders only when both sides exist — as a truth table, not a needle list.**
    ///
    /// M27: an assertion that a line is *absent* proves nothing unless the block containing it
    /// rendered, and five of six tests written against that finding were safe precisely because
    /// they were truth tables. The `expected == true` row here fails if `terms_note` stops
    /// rendering at all, which is what makes the three `false` rows mean something.
    #[test]
    fn a_term_split_needs_both_buckets_or_it_is_not_a_comparison() {
        let found = [hit()];
        // (one-term searches, multi-term searches, should a comparison render)
        let cases = [
            (0usize, 0usize, false),
            (2, 0, false),
            (0, 2, false),
            (1, 1, true),
        ];
        for (ones, manys, expected) in cases {
            let (_d, conn) = board();
            let mut at = 100.0;
            for _ in 0..ones {
                super::record_search(
                    &conn,
                    &Search {
                        session: "s",
                        lane: LANE_TEXT,
                        origin: "session",
                        query: Some("solo"),
                    },
                    &found,
                    "nest",
                    at,
                )
                .expect("recorded");
                at += 1.0;
            }
            for _ in 0..manys {
                super::record_search(
                    &conn,
                    &Search {
                        session: "s",
                        lane: LANE_TEXT,
                        origin: "session",
                        query: Some("two words"),
                    },
                    &found,
                    "nest",
                    at,
                )
                .expect("recorded");
                at += 1.0;
            }
            let got = super::searches(&conn, None).expect("counted").terms_note();
            assert_eq!(
                got.is_some(),
                expected,
                "one={ones} several={manys} rendered {got:?}"
            );
        }
    }

    /// **A browse is not a one-term search, and this is the fixture that can tell.**
    ///
    /// `amb memory recall` with no query lists recent notes and always answers, so counting it as
    /// one term would inflate the baseline the several-term bucket is judged against — the
    /// denominator failure D74 records, arriving through a default rather than a decision.
    #[test]
    fn a_browse_lands_in_neither_bucket() {
        let (_d, conn) = board();
        let found = [hit()];
        super::record_search(
            &conn,
            &Search {
                session: "s",
                lane: LANE_TEXT,
                origin: "session",
                query: None,
            },
            &found,
            "nest",
            100.0,
        )
        .expect("recorded");
        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(
            s.ran, 0,
            "a browse asks nothing, so it is not a query that ran — this said 1 until the same \
             argument the docstring above makes for the term buckets was applied to the rate"
        );
        assert_eq!(s.browsed, 1, "and it is recorded, not dropped");
        assert_eq!(s.one_term, (0, 0), "and it is not a one-term query");
        assert_eq!(s.multi_term, (0, 0));
        assert_eq!(
            s.terms_unrecorded, 0,
            "0 terms is recorded, so it is not 'unrecorded' either"
        );
    }

    /// **A lane with no query stores NULL, not zero.**
    ///
    /// `--file` and a query are not mutually exclusive on the CLI and the path lane wins, so the
    /// text is never matched. Recording its term count would describe a comparison that did not
    /// happen — M17's shape, a fixture reaching a branch the rule is not about.
    #[test]
    fn a_path_search_has_no_term_count_even_when_a_query_was_typed() {
        let (_d, conn) = board();
        let found = [hit()];
        super::record_search(
            &conn,
            &Search {
                session: "s",
                lane: LANE_PATH,
                origin: "session",
                query: Some("ignored words"),
            },
            &found,
            "nest",
            100.0,
        )
        .expect("recorded");
        let stored: Option<i64> = conn
            .query_row("SELECT terms FROM searches", [], |r| r.get(0))
            .expect("read back");
        assert_eq!(stored, None, "the path lane compared no needle");
        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(s.multi_term, (0, 0), "and it is outside the question");
        assert_eq!(
            s.terms_unrecorded, 0,
            "a path row is not an unclassified TEXT row: only lane=text can be that"
        );
    }

    /// **The reader excludes a non-text lane on its own, not because the writer never writes one.**
    ///
    /// M6's survivor. Dropping `lane = 'text'` from the bucket query reddened nothing, because
    /// `record_search` stores NULL for those lanes and `terms >= 2` over NULL is already falsy —
    /// so the filter is defence behind an invariant that another function keeps. Two layers carry
    /// the rule "a path search is outside the term question" and only the writer asserted it,
    /// which is the layer-counting arithmetic CLAUDE.md prescribes, arriving in a suite written
    /// against that very rule.
    ///
    /// A raw INSERT is the only fixture that can separate them: it is what a future writer change
    /// (or a hand-edited board) looks like from the reader's side. Without this, relaxing the
    /// writer AND the reader together would leave the suite green.
    #[test]
    fn a_path_row_carrying_a_term_count_is_still_excluded_by_the_reader() {
        let (_d, conn) = board();
        conn.execute(
            "INSERT INTO searches (session, ts, lane, origin, hits, foreign_hits, terms)
             VALUES ('s', 100.0, 'path', 'session', 1, 0, 2)",
            [],
        )
        .expect("a path row with a term count, which only a writer bug produces");
        let found = [hit()];
        super::record_search(
            &conn,
            &Search {
                session: "s",
                lane: LANE_TEXT,
                origin: "session",
                query: Some("two words"),
            },
            &found,
            "nest",
            101.0,
        )
        .expect("recorded");

        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(
            s.multi_term,
            (1, 1),
            "only the text search counts; the path row is not a several-term query"
        );
        assert_eq!(s.one_term, (0, 0));
    }

    /// **A browse is not a search that succeeded; it is not a search.**
    ///
    /// The defect this pins, measured on the real board 2026-09-11: 49 of 306 `integration` rows
    /// were devt's availability probe — `recall --json --limit 1`, no query — and all 49 answered,
    /// because a query-less recall returns the newest rows from the index and matches nothing
    /// against anything. `integration 203/306 · 0.66` therefore contained a sub-population that
    /// could not miss; without it the same lane is `154/257 · 0.60`.
    ///
    /// Both spellings of "no query" are here because both reach the same branch from different
    /// call sites: `--limit 1` with no positional argument gives `None`, and an empty string
    /// gives `Some("")`. A fixture carrying only one of them would leave the other free to drift.
    #[test]
    fn a_browse_is_counted_apart_and_leaves_every_rate_it_used_to_flatter_alone() {
        let (_d, conn) = board();
        let found = [hit()];
        recorded(
            &conn,
            LANE_TEXT,
            ORIGIN_INTEGRATION,
            Some("token"),
            &found,
            100.0,
        );
        recorded(
            &conn,
            LANE_TEXT,
            ORIGIN_INTEGRATION,
            Some(""),
            &found,
            101.0,
        );
        recorded(&conn, LANE_TEXT, ORIGIN_INTEGRATION, None, &found, 102.0);

        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(
            s.ran, 1,
            "one row carried a query; the other two carried none"
        );
        assert_eq!(
            s.answered, 1,
            "and a browse cannot answer a question nobody asked"
        );
        assert_eq!(
            s.browsed, 2,
            "both spellings of no-query land in the browse bucket"
        );
        assert_eq!(
            s.by_origin,
            vec![(ORIGIN_INTEGRATION.to_string(), 1, 1)],
            "the published per-origin rate is over queries, or it is 3/3 and always will be"
        );
    }

    /// **`terms = 0` instead of `terms IS 0` would have deleted every path search, silently.**
    ///
    /// A path row stores `terms` as NULL, so `terms = 0` is NULL for it, `NOT (lane = 'text' AND
    /// NULL)` is NULL, and SQLite's `WHERE` drops a NULL row exactly as it drops a false one. The
    /// exclusion would have removed several hundred rows while appearing to remove 49 — and in
    /// the direction that makes every number smaller, which no assertion about the browse count
    /// would notice.
    ///
    /// This is the one mistake in this change that could not be seen by reading it, which is why
    /// it gets a fixture of its own rather than an extra assertion on the test above.
    #[test]
    fn a_path_search_survives_the_browse_exclusion_because_null_is_not_zero() {
        let (_d, conn) = board();
        let found = [hit()];
        recorded(&conn, LANE_PATH, ORIGIN_SESSION, None, &found, 100.0);
        recorded(&conn, LANE_TEXT, ORIGIN_SESSION, Some(""), &found, 101.0);

        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(
            s.ran, 1,
            "a path lookup has a query — a path — and is a search; only the text row was a browse"
        );
        assert_eq!(s.browsed, 1, "and exactly one row was");
        assert_eq!(
            s.sessions, 1,
            "the session that ran the path search still counts"
        );
    }

    /// **The reader names the lane itself, rather than relying on the writer never storing one.**
    ///
    /// D51's shape, caught by replaying the mutation rather than by reading the code. Dropping
    /// `lane = 'text'` from [`is_browse`] leaves the whole suite green, because `record_search`
    /// stores `terms` as NULL for every other lane and `NULL IS 0` is already false — the guard
    /// is defence behind an invariant a different function keeps, and *"correct by accident"* is
    /// indistinguishable from correct until that function changes.
    ///
    /// A raw INSERT is the only fixture that can separate them: it is what a hand-edited board,
    /// or a future writer that starts counting terms on the path lane, looks like from the
    /// reader's side. The sibling test twenty lines up does exactly this for the term buckets,
    /// and its existence is why this hole was worth looking for at all.
    #[test]
    fn a_path_row_carrying_zero_terms_is_not_a_browse_because_the_reader_checks_the_lane() {
        let (_d, conn) = board();
        conn.execute(
            "INSERT INTO searches (session, ts, lane, origin, hits, foreign_hits, terms)
             VALUES ('s', 100.0, 'path', 'session', 1, 0, 0)",
            [],
        )
        .expect("a path row with a term count, which only a writer bug produces");

        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(
            s.browsed, 0,
            "a path lookup is not a query-less recall, whatever its term column happens to say"
        );
        assert_eq!(s.ran, 1, "and it is still a search that ran");
    }

    /// **A browse that happens to return a foreign note is not evidence about cross-repo reach.**
    ///
    /// `crossed` and `sessions` are the two counts easiest to leave behind when a population is
    /// narrowed, because neither is a ratio on its own — they are the *denominator's* companions,
    /// printed beside `ran` and read against it. A session that only ever browsed has not been
    /// exposed to retrieval at all, and Q10's differentiator cannot be evidenced by a row that
    /// returned the newest note in the vault regardless of what was asked.
    #[test]
    fn a_browse_moves_neither_the_cross_repo_count_nor_the_session_exposure() {
        let (_d, conn) = board();
        let foreign = [note("elsewhere")];
        super::record_search(
            &conn,
            &Search {
                session: "only-ever-browsed",
                lane: LANE_TEXT,
                origin: ORIGIN_INTEGRATION,
                query: None,
            },
            &foreign,
            "nest",
            100.0,
        )
        .expect("recorded");

        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(
            s.browsed, 1,
            "the row is recorded — the cost was paid and is not hidden"
        );
        assert_eq!(s.ran, 0);
        assert_eq!(
            s.crossed, 0,
            "a foreign hit nobody asked for is not cross-repo reach"
        );
        assert_eq!(s.sessions, 0, "browsing is not exposure to retrieval");
        assert!(
            s.by_origin.is_empty(),
            "an origin that only browsed did not search, and a 0/0 row is padding (M23)"
        );
    }

    /// **The browse line fires on what was excluded, and a truth table is what proves it.**
    ///
    /// `browsed > 0` relaxed to `>= 0` is the single commonest survivor in this codebase's
    /// renderers — thirty-seven of `status.rs`'s forty in one round sat on exactly that shape
    /// (M27). A presence-only test cannot see it; the `false` row here is what does, and the
    /// `true` rows are what stop the `false` row being vacuous.
    #[test]
    fn the_browse_note_fires_only_when_something_was_actually_excluded() {
        for (browsed, expected) in [(0usize, false), (1, true), (49, true)] {
            let s = Searches {
                browsed,
                ..Default::default()
            };
            assert_eq!(
                s.browse_note().is_some(),
                expected,
                "browsed = {browsed} should {} a line",
                if expected { "produce" } else { "produce no" }
            );
        }
    }

    /// **Every prose sentence `Searches` can print, checked as a class.**
    ///
    /// M24's defect is a wrapped string literal whose continuation keeps its indentation, so the
    /// rendered line carries a run of spaces mid-sentence. `contains` cannot see it: each needle
    /// sits on one side of the damage. One renderer here already had that assertion — and the
    /// rule has five renderers in this file and had one assertion, which is CLAUDE.md's own
    /// "grep the literal, count the renderers, count the assertions" arithmetic coming due on the
    /// file that records it. `terms_note` is a wrapped literal too, and guarding only the one I
    /// had just written is how D86, D88 and D90 each became a second instance of a defect fixed
    /// in the same file hours earlier.
    ///
    /// A property, not a needle list: any sentence added to `Searches` is covered the moment it
    /// is returned here.
    #[test]
    fn no_sentence_searches_prints_leaks_a_wrapped_literals_indentation() {
        let (_d, conn) = board();
        let found = [hit()];
        let mut at = 100.0;
        let mut rec = |origin: &str, query: &str, found: &[IndexedNote]| {
            recorded(&conn, LANE_TEXT, origin, Some(query), found, at);
            at += 1.0;
        };
        // Populated so that EVERY optional sentence has something to say: two origins, both term
        // buckets, and a cross-repo hit. A fixture that leaves one silent proves nothing about it.
        rec("session", "solo", &found);
        rec("session", "two words", &[]);
        rec("integration", "swept", &found);
        // A browse, so `browse_note` has something to say. Without this row it returns `None`,
        // is skipped by the `flatten` below, and joins the array while being checked by nothing
        // — the vacuous-needle shape M27 records, arriving in the test written to prevent it.
        rec("integration", "", &found);
        let foreign = IndexedNote {
            id: NoteId::observation("elsewhere", "f"),
            ..hit()
        };
        super::record_search(
            &conn,
            &Search {
                session: "s",
                lane: LANE_TEXT,
                origin: "session",
                query: Some("x y"),
            },
            &[foreign],
            "nest",
            200.0,
        )
        .expect("recorded");

        let s = super::searches(&conn, None).expect("counted");
        let sentences = [
            Some(s.note(1)),
            s.browse_note(),
            s.origin_note(),
            s.terms_note(),
            Some(s.crossed_note()),
        ];
        let mut seen = 0;
        for line in sentences.into_iter().flatten() {
            seen += 1;
            // The *body*, not the line: every receipt sentence opens with a deliberate two-space
            // indent, so checking the whole string would fail on the layout it is supposed to
            // have. The defect being guarded is a run of spaces *mid-sentence*.
            assert!(
                !line.trim_start().contains("  "),
                "a wrapped literal leaked its indentation: {line:?}"
            );
            crate::assert_rendered_shape("Searches sentence", &line);
        }
        assert_eq!(
            seen, 5,
            "the fixture must reach every sentence, or the ones it misses are unguarded"
        );
    }

    /// **A machine caller does not vote in a comparison about how people ask.**
    ///
    /// The two buckets are only comparable if they draw from the same population. devt's bridge
    /// tokenises a task and issues one search per token, so every row it writes is single-term by
    /// construction — left in, it would pack the one-term bucket with traffic of its own shape
    /// while the several-term bucket stayed purely human. Two ratios over different populations,
    /// printed as a comparison: question 1 of the ratio rule, inside the instrument built to
    /// answer it.
    ///
    /// A truth-table shape rather than an absence list: the `session` rows prove the buckets
    /// rendered at all, so the zeroes for the machine rows mean something (M27).
    #[test]
    fn only_a_person_s_query_shape_counts_toward_the_term_split() {
        let (_d, conn) = board();
        let found = [hit()];
        let mut at = 100.0;
        let mut rec = |origin: &str, query: &str, found: &[IndexedNote]| {
            recorded(&conn, LANE_TEXT, origin, Some(query), found, at);
            at += 1.0;
        };
        // The human population: one of each shape, the several-term one missing.
        rec("session", "solo", &found);
        rec("session", "two words", &[]);
        // Machine traffic of both shapes, all answering — the flattering direction.
        rec("integration", "solo", &found);
        rec("integration", "also solo", &found);
        rec("probe", "deliberately obscure phrase", &found);

        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(s.ran, 5, "every search is still a cost that was paid");
        assert_eq!(
            s.one_term,
            (1, 1),
            "two integration one-term rows must not join the human baseline"
        );
        assert_eq!(
            s.multi_term,
            (1, 0),
            "and the probe's several-term row must not join the population under test"
        );
        let line = s.terms_note().expect("both human buckets present");
        assert!(
            line.contains("one 1/1") && line.contains("several 0/1"),
            "{line}"
        );
        assert!(
            line.contains("asked by a person"),
            "the line names the population it counted, or a reader assumes all searches: {line}"
        );
    }

    /// **A row from before the column is excluded and counted, never coalesced to a browse.**
    ///
    /// This is why the migration is nullable. `sum(terms >= 2)` over NULL is NULL rather than 0,
    /// and a silent `coalesce` there would place every historical row in the browse bucket —
    /// D95's shape, evidence authored by a migration rather than measured.
    #[test]
    fn a_row_predating_the_column_is_reported_rather_than_bucketed() {
        let (_d, conn) = board();
        let found = [hit()];
        // Exactly what the migration leaves behind: a text search with no term count.
        conn.execute(
            "INSERT INTO searches (session, ts, lane, origin, hits, foreign_hits, terms)
             VALUES ('old', 50.0, 'text', 'session', 1, 0, NULL)",
            [],
        )
        .expect("legacy row");
        // M9's survivor: an *integration* row that also predates the column. This board had 17
        // of them, and counting them as unclassified HUMAN exposure overstates the very number
        // published to qualify the human ratio. No fixture reached the branch until this one.
        conn.execute(
            "INSERT INTO searches (session, ts, lane, origin, hits, foreign_hits, terms)
             VALUES ('old', 51.0, 'text', 'integration', 1, 0, NULL)",
            [],
        )
        .expect("legacy machine row");
        super::record_search(
            &conn,
            &Search {
                session: "s",
                lane: LANE_TEXT,
                origin: "session",
                query: Some("solo"),
            },
            &found,
            "nest",
            100.0,
        )
        .expect("recorded");
        super::record_search(
            &conn,
            &Search {
                session: "s",
                lane: LANE_TEXT,
                origin: "session",
                query: Some("two words"),
            },
            &[],
            "nest",
            101.0,
        )
        .expect("recorded");

        let s = super::searches(&conn, None).expect("counted");
        assert_eq!(s.ran, 4, "both legacy rows are still searches that ran");
        assert_eq!(s.one_term, (1, 1), "and it is in neither bucket");
        assert_eq!(s.multi_term, (1, 0));
        assert_eq!(
            s.terms_unrecorded, 1,
            "only the HUMAN unclassified row is reported: the machine one qualifies no ratio here"
        );

        let line = s.terms_note().expect("both buckets present");
        assert!(
            line.contains("predate(s) the column"),
            "the exposure is published beside the ratio: {line}"
        );
        assert!(
            line.contains("one 1/1") && line.contains("several 0/1"),
            "{line}"
        );
    }

    /// Every search is a row, because every search is a cost that was paid.
    ///
    /// **This is CLAUDE.md's second question, asserted rather than assumed.** The cheap
    /// implementation was a sentinel row in `note_events`, whose key is
    /// `(session, kind, scope, slug, event)` — five searches in one session would have been one
    /// row, understating the cost while the numerator was untouched, which improves the ratio for
    /// free and is invisible because nothing is broken.
    ///
    /// Deleting the row for the repeated search, or keying this table on anything a repeat would
    /// collide with, reddens here.
    #[test]
    fn a_repeated_search_is_a_second_row_not_the_same_one() {
        let (_d, conn) = board();

        let none: &[IndexedNote] = &[];
        let local = [note("nest")];
        let mixed = [note("nest"), note("elsewhere")];

        // **Every text row carries a real query, and it did not always.** This fixture passed
        // `None` throughout, which was invisible while a browse counted in `ran` — the moment
        // browses were excluded, three of its four rows left the population and the test claiming
        // "one row per search" was measuring one row per browse. M17's shape: a fixture that
        // stops reaching the branch its rule is about, found by the rule changing under it.
        let rec = |sess, lane, query, found: &[IndexedNote], at| {
            super::record_search(
                &conn,
                &Search {
                    session: sess,
                    lane,
                    origin: "session",
                    query,
                },
                found,
                "nest",
                at,
            )
            .expect("recorded")
        };
        rec("sess-a", LANE_TEXT, Some("q"), none, 100.0);
        rec("sess-a", LANE_TEXT, Some("q"), none, 101.0); // the same query again
        rec("sess-a", LANE_PATH, None, &mixed, 102.0);
        rec("sess-b", LANE_TEXT, Some("q"), &local, 103.0);

        let all = super::searches(&conn, None).expect("counts");
        assert_eq!(all.ran, 4, "one row per search, not per distinct search");
        assert_eq!(all.answered, 2, "two of the four found something");
        assert_eq!(all.sessions, 2);
        assert_eq!(
            all.crossed, 1,
            "only the search that returned another project's note crossed a repository"
        );

        // And the window scopes it, so `status` counts what D87 says it counts.
        let windowed = super::searches(&conn, Some(102.0)).expect("counts");
        assert_eq!(windowed.ran, 2, "searches before the window are outside it");
        assert_eq!(windowed.sessions, 2);
    }

    /// A zero from a lane that never ran and a zero from a lane that ran and missed differ.
    ///
    /// D59 retires the injection layer partly on "nothing ever reached for unprompted". These
    /// two states printed identically before D89, and they are opposite findings.
    #[test]
    fn never_searching_and_always_missing_do_not_read_the_same() {
        let never = Searches::default();
        let missed = Searches {
            ran: 6,
            answered: 0,
            sessions: 2,
            crossed: 0,
            by_origin: Vec::new(),
            ..Default::default()
        };
        let found = Searches {
            ran: 6,
            answered: 5,
            sessions: 2,
            crossed: 0,
            by_origin: Vec::new(),
            ..Default::default()
        };
        let (a, b, c) = (never.note(0), missed.note(0), found.note(0));
        assert_ne!(a, b, "never run must not read like run-and-missed");
        assert_ne!(b, c, "missed must not read like answered");
        assert!(a.contains("never run"), "{a}");
        assert!(
            b.contains("retrieval is failing, not unwanted"),
            "a lane that ran and never answered is a retrieval finding: {b}"
        );
        assert!(c.contains("5 answered"), "{c}");
    }

    /// The window is what makes D59's floor mean the thing D79 defined.
    ///
    /// **Opening twice must not restart it.** A measurement that resets by repeating a command is
    /// one that can be retried until it reads well, and this receipt's floor retires a feature.
    #[test]
    fn a_window_opens_once_and_reopens_only_when_told() {
        let (_dir, c) = board();
        assert_eq!(
            window_start(&c, INJECTION_WINDOW).expect("read"),
            None,
            "no window until someone opens one — never dated from the board's creation"
        );

        assert_eq!(
            window_open(&c, INJECTION_WINDOW, 100.0, false).expect("open"),
            WindowChange::Opened
        );
        assert_eq!(
            window_start(&c, INJECTION_WINDOW).expect("read"),
            Some(100.0)
        );

        assert_eq!(
            window_open(&c, INJECTION_WINDOW, 200.0, false).expect("second open"),
            WindowChange::AlreadyOpen(100.0),
            "an accidental second open must not move the start"
        );
        assert_eq!(
            window_start(&c, INJECTION_WINDOW).expect("read"),
            Some(100.0),
            "and must not have moved it as a side effect either"
        );

        assert_eq!(
            window_open(&c, INJECTION_WINDOW, 300.0, true).expect("reopen"),
            WindowChange::Reopened { from: 100.0 }
        );
        assert_eq!(
            window_start(&c, INJECTION_WINDOW).expect("read"),
            Some(300.0)
        );
    }

    /// The default is the open window, and that is the arm with no other guard.
    ///
    /// **Each arm asserted separately, because the bug this prevents is one arm changing.** The
    /// dangerous mutation is the last one silently returning `None`: every ratio would revert to
    /// all-time, print a plausible number, and read as though D79's window were being honoured.
    #[test]
    fn status_counts_over_the_open_window_unless_told_otherwise() {
        let now = 1_000_000.0;
        let opened = now - 3_600.0;

        let (since, said) = counting_window(None, false, Some(opened), now);
        assert_eq!(since, Some(opened), "the open window is the default");
        assert!(said.contains("window opened"), "{said}");

        let (since, said) = counting_window(None, false, None, now);
        assert_eq!(since, None, "no window means all time, not a made-up date");
        assert!(said.contains("no measurement window is open"), "{said}");

        let (since, said) = counting_window(None, true, Some(opened), now);
        assert_eq!(since, None, "--all-time overrides an open window");
        assert!(said.contains("every event"), "{said}");

        let (since, said) = counting_window(Some(2), false, Some(opened), now);
        assert_eq!(
            since,
            Some(now - 2.0 * 86_400.0),
            "--days is a different question and wins"
        );
        assert!(said.contains("2 day(s)"), "{said}");
    }

    /// The window is the difference between two verdicts, not a cosmetic filter.
    ///
    /// Built from the shape that actually occurred: events recorded before the window opened —
    /// a hand-run probe among them — plus events after it. All-time counts both and reads as a
    /// worse ratio than the corpus D79 asked about.
    #[test]
    fn the_window_excludes_what_was_recorded_before_it_opened() {
        let (_dir, c) = board();
        c.execute_batch(
            "INSERT INTO note_events VALUES ('probe','observation','nest','a','injected',10.0,'advice');
             INSERT INTO note_events VALUES ('probe','observation','nest','b','injected',10.0,'advice');
             INSERT INTO note_events VALUES ('real','observation','nest','c','injected',100.0,'advice');
             INSERT INTO note_events VALUES ('real','observation','nest','c','cited',101.0,'advice');",
        )
        .expect("stage a ledger straddling the window");

        let all = super::receipt(&c, None).expect("all time");
        assert_eq!((all.injected, all.cited, all.sessions), (3, 1, 2));

        let windowed = super::receipt(&c, Some(50.0)).expect("windowed");
        assert_eq!(
            (windowed.injected, windowed.cited, windowed.sessions),
            (1, 1, 1),
            "the probe's injections are outside the window and must not be in the denominator"
        );
        assert!(
            windowed.ratio() > all.ratio(),
            "the window is load-bearing: all-time {:.2} vs windowed {:.2}",
            all.ratio(),
            windowed.ratio()
        );
    }

    /// **The tie-break, pinned as behaviour rather than left as an implementation detail.**
    ///
    /// A `cited` row carries no lane, so a note shown by *both* lanes in one session could be
    /// credited to either. `receipt` credits it to recency and excludes it from the path lane, so
    /// the numerators partition — which is right, and is also a choice that silently decides
    /// `MEMORY-DESIGN.md` §6's comparison whenever ties are a large share of the cites. On the
    /// real board, 2026-09-09, they were 11 of 20.
    ///
    /// Seeded to make both halves fail separately: note `a` is shown by both lanes, note `b` by
    /// path only. Dropping the `Some("injected")` exclusion makes `cited_after_file` 2; deriving
    /// `cited_both_lanes` from anything but the difference makes it 0. Neither survives.
    #[test]
    fn a_cite_shown_by_both_lanes_lands_under_recency_and_is_reported_as_a_tie() {
        let (_dir, c) = board();
        c.execute_batch(
            "INSERT INTO note_events VALUES ('s','observation','nest','a','injected',100.0,'advice');
             INSERT INTO note_events VALUES ('s','observation','nest','a','injected_file',100.0,'advice');
             INSERT INTO note_events VALUES ('s','observation','nest','a','cited',101.0,'advice');
             INSERT INTO note_events VALUES ('s','observation','nest','b','injected_file',100.0,'advice');
             INSERT INTO note_events VALUES ('s','observation','nest','b','cited',101.0,'advice');",
        )
        .expect("stage one tie and one path-only cite");

        let r = super::receipt(&c, None).expect("receipt");
        assert_eq!(
            (r.injected, r.cited),
            (1, 1),
            "the tie is credited to recency"
        );
        assert_eq!(
            (r.injected_file, r.cited_after_file),
            (2, 1),
            "path is credited only with the cite recency never showed"
        );
        assert_eq!(r.cited_both_lanes, 1, "and the tie is reported, not hidden");
        assert_eq!(
            r.cited + r.cited_after_file + r.unprompted,
            2,
            "the three numerators still partition the cites — that property is what made the \
             tie-break look like bookkeeping, and it holds either way"
        );
    }

    /// A repeat cite in one session is a no-op, and the count says so.
    ///
    /// **The count is the message, so the count is what is asserted** — not the sentence around
    /// it. `Redacted.removed` (M27), the capture marker (M51) and `export.rs`'s `written` (M54)
    /// were each a working writer whose only reader was a print nobody tested, and each could go
    /// to zero forever while the surface still rendered.
    #[test]
    fn citing_the_same_note_twice_in_one_session_records_once_and_reports_the_repeat() {
        let (_dir, c) = board();
        let id = NoteId::scoped(OBSERVATION, "nest", "a");

        assert_eq!(
            record_cited(&c, "s", std::slice::from_ref(&id), 10.0).expect("first"),
            1,
            "the first cite is new"
        );
        assert_eq!(
            record_cited(&c, "s", std::slice::from_ref(&id), 11.0).expect("second"),
            0,
            "the second is absorbed by the primary key — right for the denominator (D77), and \
             the caller has to be able to say so rather than claim a second vote"
        );
        assert_eq!(
            record_cited(&c, "other", std::slice::from_ref(&id), 12.0).expect("other session"),
            1,
            "a different session citing the same note is a different fact"
        );
    }

    /// The three states of a cite are three sentences, not one.
    ///
    /// D87's rule: "already open" and "opened" must not print the same thing. Nothing here is
    /// hidden behind a count the reader has to subtract for themselves.
    #[test]
    fn render_cited_distinguishes_nothing_from_new_from_already_recorded() {
        assert!(
            render_cited(&Cited::default()).contains("nothing"),
            "an empty cite is not a silent success"
        );

        let fresh = Cited {
            ids: vec!["nest/a".into(), "nest/b".into()],
            recorded: 2,
        };
        let said = render_cited(&fresh);
        assert!(said.contains("recorded 2"), "{said}");
        assert!(
            !said.contains("already"),
            "nothing was already there, so nothing is said about it: {said}"
        );

        let repeat = Cited {
            ids: vec!["nest/a".into(), "nest/b".into()],
            recorded: 1,
        };
        let said = render_cited(&repeat);
        assert!(said.contains("recorded 1"), "{said}");
        assert!(
            said.contains("1 already"),
            "the repeat is stated, not left to be derived from two numbers: {said}"
        );
        assert!(said.contains("nest/b"), "every id is still listed: {said}");
        // **`contains` describes points, and a renderer's defects live between them** (M24, and
        // M76 the same week). Dropping the per-row newline yields "  nest/a  nest/b" and every
        // needle above still passes, because each one lands on one side of the damage. The shape
        // is the assertion: one id per line, and the ids are the last lines.
        let tail: Vec<&str> = said.lines().rev().take(2).collect();
        assert_eq!(
            tail,
            vec!["  nest/b", "  nest/a"],
            "each id needs its own line, not a run-on: {said:?}"
        );
    }

    /// The tie note fires exactly when a cite was ambiguous, and names the lane it went to.
    ///
    /// **A truth table, not a needle list.** M27: an absence-only assertion has an unproven
    /// premise — the `None` row alone would pass if `tie_note` returned `None` unconditionally.
    /// The presence row is what proves the guard is the thing being tested.
    #[test]
    fn the_tie_note_fires_only_when_a_cite_was_shown_by_both_lanes() {
        let mut r = receipt(2, 10, 4, 0);
        assert_eq!(r.tie_note(), None, "no ties, nothing to disclose");

        r.cited_both_lanes = 3;
        let said = r.tie_note().expect("ties are a disclosure");
        assert!(said.contains('3'), "the count has to be in it: {said}");
        assert!(
            said.contains("recency"),
            "naming the lane the ties went to is the whole point — \"3 were ambiguous\" still \
             lets a reader assume they were split or dropped: {said}"
        );
    }

    /// `Cited`'s machine surface carries what its text surface does.
    ///
    /// **The text renderer had three tests and the JSON had none** — M26's asymmetry, in a struct
    /// added during the same session that fixed M26's asymmetry in `Status::to_json`. Replacing
    /// the whole body with `Default::default()` survived the suite. `--json` is the surface devt
    /// reads, so it is the one where silence costs something.
    #[test]
    fn the_cited_envelope_carries_the_counts_the_text_does() {
        let c = Cited {
            ids: vec!["nest/a".into(), "nest/b".into(), "nest/c".into()],
            recorded: 1,
        };
        let j = c.to_json();
        assert_eq!(j["recorded"], 1);
        // Derived, so it is the field most likely to drift from the sentence beside it.
        assert_eq!(
            j["already"], 2,
            "already = ids - recorded, not a second count"
        );
        assert_eq!(
            j["cited"].as_array().map(|a| a.len()),
            Some(3),
            "every id travels, not just the newly recorded ones"
        );
    }

    /// The reversal test is arithmetic, and arithmetic needs fixtures that can tell operators apart.
    ///
    /// **Four mutants survived the truth table above** — `/`→`*`, `/`→`%`, `-`→`/` and `+`→`*` —
    /// because that test asserts *which branch fired* on numbers where every operator agrees. M17's
    /// shape: the assertion is on the right function and the fixture never reaches the distinction.
    ///
    /// Each row below was searched for rather than guessed: it is a case where the named swap
    /// changes the branch, so the row dies if the operator changes and no other row has to.
    #[test]
    fn the_reversal_arithmetic_is_pinned_by_fixtures_that_separate_the_operators() {
        // (cited, injected, cited_after_file, injected_file, ties, expect_reversal, kills)
        let cases = [
            (1, 5, 0, 5, 1, true, "`-` -> `/` and `+` -> `*`"),
            (1, 5, 4, 5, 1, false, "`/` -> `%`"),
            (2, 5, 0, 10, 1, false, "`/` -> `*`"),
        ];
        for (cited, injected, after_file, injected_file, ties, expect, kills) in cases {
            let mut r = receipt(3, injected, cited, 0);
            r.injected_file = injected_file;
            r.cited_after_file = after_file;
            r.cited_both_lanes = ties;
            let said = r.tie_note().expect("ties are present in every row");
            assert_eq!(
                said.contains("reverses"),
                expect,
                "reversal detection wrong for {cited}/{injected} vs {after_file}/{injected_file} \
                 with {ties} tie(s) — this row is what kills {kills}: {said}"
            );
        }
    }

    /// The tie count is a fraction of the cites a lane could own, never of every cite.
    ///
    /// **`unprompted` had no injection in its session, so it cannot be a tie.** Dividing by it put
    /// `11 of 20` under a headline reading `19 cited` — one quantity, two totals, one page.
    #[test]
    fn the_tie_count_is_a_share_of_attributable_cites_not_of_every_cite() {
        let mut r = receipt(2, 10, 4, 1);
        r.cited_after_file = 2;
        r.injected_file = 8;
        r.cited_both_lanes = 3;
        // 4 recency + 2 path = 6 attributable; the 1 unprompted is not a lane's to claim.
        let said = r.tie_note().expect("ties");
        assert!(
            said.contains("3 of 6"),
            "the denominator must exclude unprompted: {said}"
        );
        assert!(!said.contains("of 7"), "unprompted crept back in: {said}");
    }

    /// When the ties decide the ordering, the receipt says so; when they do not, it does not.
    ///
    /// **A truth table, because the interesting arm is the one that makes a claim.** An assertion
    /// only on the mild wording would pass against a function that never escalates, which is the
    /// same hole an absence-only test has (M27). Numbers chosen so each arm is unambiguous rather
    /// than marginal.
    #[test]
    fn the_tie_note_escalates_only_when_the_other_rule_would_reverse_the_lanes() {
        // Shipped: recency 9/100 = 0.09, path 1/100 = 0.01 — recency ahead.
        // Flipped: recency 1/100 = 0.01, path 9/100 = 0.09 — path ahead. Reverses.
        let mut r = receipt(3, 100, 9, 0);
        r.injected_file = 100;
        r.cited_after_file = 1;
        r.cited_both_lanes = 8;
        let said = r.tie_note().expect("ties");
        assert!(
            said.contains("reverses") && said.contains("§6"),
            "the ties decide the comparison and the receipt has to say so, not merely qualify it: \
             {said}"
        );

        // Shipped: recency 9/100 = 0.09, path 30/100 = 0.30 — path ahead.
        // Flipped: recency 8/100 = 0.08, path 31/100 = 0.31 — path still ahead. No reversal.
        let mut r = receipt(3, 100, 9, 0);
        r.injected_file = 100;
        r.cited_after_file = 30;
        r.cited_both_lanes = 1;
        let said = r.tie_note().expect("ties");
        assert!(
            !said.contains("reverses"),
            "one tie does not overturn a 3x gap, and claiming it would be the mirror of the \
             defect this line exists to fix: {said}"
        );
        assert!(
            said.contains("attribution rule apart"),
            "the milder form still has to disclose that a convention is in play: {said}"
        );
    }

    fn receipt(sessions: usize, injected: usize, cited: usize, unprompted: usize) -> Receipt {
        Receipt {
            injected,
            cited,
            injected_file: 0,
            cited_after_file: 0,
            unprompted,
            sessions,
            // Equal by default so the D74 lane caveat stays silent in tests that are about
            // something else. The asymmetry has its own tests below.
            recency_sessions: sessions,
            path_sessions: sessions,
            by_force: Vec::new(),
            // Zero for the same reason the two session counts are equal: silent by default, so a
            // test about something else is not reading a caveat it did not ask for.
            cited_both_lanes: 0,
        }
    }
    /// The caveat fires exactly when the two lanes had different exposure.
    ///
    /// **This is the finding it exists for, as data.** On the real board it read `0/8 · 0.00` by
    /// path against `4/29 · 0.14` by recency, which invites the conclusion that path anchoring is
    /// losing. All eight path events came from one session and all 29 recency events from three:
    /// `PreToolUse` fires only on a Read/Edit/Write tool call, so a session reading files through
    /// `Bash` contributes to one denominator and not the other.
    #[test]
    fn the_lane_caveat_fires_only_when_exposure_actually_differs() {
        let mut r = receipt(3, 29, 4, 0);
        r.injected_file = 8;
        r.recency_sessions = 3;
        r.path_sessions = 1;
        let caveat = r
            .lane_caveat()
            .expect("differing exposure must be declared");
        assert!(caveat.contains("recency fired in 3 session(s), path in 1"));

        // Equal exposure is a real comparison and must say nothing.
        r.path_sessions = 3;
        assert_eq!(r.lane_caveat(), None);

        // More path exposure than recency is not a warning either — the caveat is about the
        // denominator being understated, not about the lanes differing in any direction.
        r.path_sessions = 5;
        assert_eq!(r.lane_caveat(), None);
    }
    /// Nothing injected at all is not an exposure problem; it is an empty receipt.
    #[test]
    fn an_empty_receipt_carries_no_lane_caveat() {
        let mut r = receipt(0, 0, 0, 0);
        r.recency_sessions = 0;
        r.path_sessions = 0;
        assert_eq!(r.lane_caveat(), None);

        // A receipt this shape cannot arise from the production query — a lane with no
        // injections has no sessions either, and the equivalence test below owns that invariant
        // — so this row is not a behavior claim. It pins the all-zero gate as the *first*
        // decision: a receipt that somehow violates the invariant fails safe to silence rather
        // than printing a caveat about lanes that never fired. M52's one survivor lived here:
        // flipping the gate's second `==` was equivalent everywhere the invariant holds, and
        // only an impossible receipt can see the gate at all (the kept-vacuous-needle rule,
        // with the vacancy spelled out).
        r.recency_sessions = 2;
        r.path_sessions = 1;
        assert_eq!(
            r.lane_caveat(),
            None,
            "an inconsistent receipt stays silent, never alarming"
        );
    }
    /// D59's floor must not fire on a small sample — the failure that would retire the layer for
    /// a run of quiet afternoons rather than for a real absence of value.
    #[test]
    fn the_injection_verdict_waits_for_a_sample() {
        assert!(matches!(
            receipt(2, 7, 0, 0).verdict(&crate::hooks::HookState::Installed),
            Verdict::TooEarly { .. }
        ));
        // Sessions alone are not enough, and neither are injections alone.
        assert!(matches!(
            receipt(VERDICT_MIN_SESSIONS, 3, 0, 0).verdict(&crate::hooks::HookState::Installed),
            Verdict::TooEarly { .. }
        ));
        assert!(matches!(
            receipt(3, VERDICT_MIN_INJECTED, 0, 0).verdict(&crate::hooks::HookState::Installed),
            Verdict::TooEarly { .. }
        ));
    }
    /// **The exact receipt that would have withdrawn the layer must refuse to, when the layer
    /// was never running.**
    ///
    /// This is the defect written down as a test. `install --memory` describes the complete
    /// desired hook state, so a later `amb install` for a mode change removed all three memory
    /// entries — correctly, and printing every removal. Nobody was reading. The ratio then sat at
    /// zero for weeks, and D59 reads a sustained zero with nothing reached for unprompted as its
    /// strongest evidence to withdraw. It is the weakest: a negative result from an uninstalled
    /// feature is indistinguishable from a negative result.
    ///
    /// D54's own argument, turned back on the mechanism D54 produced — a condition that cannot
    /// tell "not working" from "not running" is not a condition.
    #[test]
    fn a_layer_that_never_ran_gets_no_verdict_however_bad_the_numbers_look() {
        let n = VERDICT_MIN_SESSIONS;
        let i = VERDICT_MIN_INJECTED;
        let damning = receipt(n, i, 1, 0);

        // Same receipt, both ways. Installed, this is D59 firing.
        assert_eq!(
            damning.verdict(&crate::hooks::HookState::Installed),
            Verdict::Withdraw,
            "the numbers really are bad — that is what makes the other half matter"
        );

        let missing = vec!["SessionStart".to_string(), "PreToolUse".to_string()];
        assert_eq!(
            damning.verdict(&crate::hooks::HookState::Incomplete {
                missing: missing.clone(),
                total: 3,
            }),
            Verdict::NotRunning {
                missing: missing.clone()
            },
            "identical numbers must not withdraw a layer that was switched off"
        );

        // `Unknown` is not `Absent`. An unreadable settings file is not proof the layer is off,
        // and suppressing every verdict on that basis would be its own confidently wrong reading.
        assert_eq!(
            damning.verdict(&crate::hooks::HookState::Unknown),
            Verdict::Withdraw,
            "an unverifiable hook state must not silently suspend D59"
        );
    }
    /// The distinction the condition exists to draw: a corpus nobody wants, versus one whose
    /// retrieval is putting the wrong notes forward. Same low ratio, different fix.
    #[test]
    fn a_low_ratio_only_withdraws_when_nothing_is_ever_reached_for() {
        let n = VERDICT_MIN_SESSIONS;
        let i = VERDICT_MIN_INJECTED;
        assert_eq!(
            receipt(n, i, 1, 0).verdict(&crate::hooks::HookState::Installed),
            Verdict::Withdraw
        );
        assert_eq!(
            receipt(n, i, 1, 1).verdict(&crate::hooks::HookState::Installed),
            Verdict::RetrievalSuspect,
            "a note reached for unprompted is a note that is wanted"
        );
        assert_eq!(
            receipt(n, i, i / 2, 0).verdict(&crate::hooks::HookState::Installed),
            Verdict::Earning
        );
    }

    /// A receipt with **both lanes actually populated**, which no other test builds.
    ///
    /// `receipt()` zeroes `injected_file` and `cited_after_file` — the obvious skeleton value, and
    /// the reason four mutants survived (M23). Zero is the additive identity, so every
    /// `x + <file field>` in the receipt is indistinguishable from `x - <file field>` in every
    /// existing fixture; `+` -> `*` dies in the same expressions because `x * 0` is not `x`.
    ///
    /// **The zeroed lane is `PreToolUse`** — the same lane D42 had to correct for being left out
    /// of the denominator, and the one D74's caveat protects from misreading. The fixture
    /// reproduced as a default the omission the design has twice had to fix in production.
    fn both_lanes() -> Receipt {
        Receipt {
            injected: 20,
            cited: 5,
            injected_file: 10,
            cited_after_file: 3,
            unprompted: 0,
            sessions: 4,
            recency_sessions: 4,
            path_sessions: 4,
            by_force: Vec::new(),
            // Deliberately 0: this fixture pins the three *ratios*, and a non-zero tie count
            // would add a caveat line to every render that reads it. The tie-break has its own
            // fixtures below, where it is the thing under test rather than a passenger.
            cited_both_lanes: 0,
        }
    }

    /// **Every ratio counts what it says it counts, and the three are not each other.**
    ///
    /// Kills `cited + cited_after_file` -> `-` (369), `session_ratio -> 1.0` (376) and
    /// `file_ratio -> 0.0` (386). Each is a number `amb memory status` prints beside a verdict
    /// that can retire the layer, and none was pinned to a value.
    #[test]
    fn the_three_ratios_each_count_their_own_lane_and_the_whole_counts_both() {
        let r = both_lanes();
        // 5 of 20 by recency, 3 of 10 by path, 8 of 30 overall. Chosen so no two are equal and
        // none is 0 or 1 — a constant cannot satisfy any of them, let alone all three.
        assert!(
            (r.session_ratio() - 0.25).abs() < 1e-9,
            "{}",
            r.session_ratio()
        );
        assert!((r.file_ratio() - 0.30).abs() < 1e-9, "{}", r.file_ratio());
        assert!(
            (r.ratio() - 8.0 / 30.0).abs() < 1e-9,
            "the whole receipt is both numerators over both denominators (D42): {}",
            r.ratio()
        );
        assert!(
            r.session_ratio() < r.ratio() && r.ratio() < r.file_ratio(),
            "and the three are distinct numbers, not one number printed three times"
        );
    }

    /// **D42's rule at its second site.**
    ///
    /// `ratio()` sums both lanes for the denominator and is guarded. `verdict()` sums them again
    /// for the sample-size floor and was not — the shared fixture pins `injected_file` to 0, so
    /// `+` and `-` agree in every existing test (M23). D90's shape: one rule, two sites, one
    /// assertion.
    #[test]
    fn the_sample_floor_counts_both_lanes_and_neither_alone_would_reach_it() {
        let mut r = receipt(VERDICT_MIN_SESSIONS, 30, 0, 0);
        r.injected_file = 25;
        // 30 and 25 are each below the floor; 55 is above it. Were the lanes not summed, this
        // receipt would still be waiting for a sample it already has.
        // A compile-time check, per clippy: if either constant moves past these the
        // fixture stops demonstrating what its name claims, and that should not wait
        // for someone to run the test.
        const { assert!(30 < VERDICT_MIN_INJECTED && 25 < VERDICT_MIN_INJECTED) };
        assert!(
            !matches!(
                r.verdict(&crate::hooks::HookState::Installed),
                Verdict::TooEarly { .. }
            ),
            "both lanes are injections and both count toward the floor (D42)"
        );
    }

    /// **The purest form of D74, and the fixture could not express it.**
    ///
    /// `the_lane_caveat_fires_only_when_exposure_actually_differs` sets *both* lanes non-zero, so
    /// both halves of the first guard are false and no mutation of it changes the answer. The
    /// discriminating case is the path lane never firing at all: `by path 0/0` printed beside
    /// `by recency 4/29` is D74's misreading with nothing whatever on one side, which is when the
    /// caveat matters most. Kills `&&` -> `||` and `injected == 0` -> `!= 0` (147).
    #[test]
    fn a_lane_that_never_fired_is_the_case_the_caveat_most_needs_to_cover() {
        let mut r = receipt(3, 29, 4, 0);
        r.injected_file = 0;
        r.recency_sessions = 3;
        r.path_sessions = 0;
        let caveat = r
            .lane_caveat()
            .expect("a lane with no exposure at all must be declared, not left to read as 0/0");
        assert!(
            caveat.contains("recency fired in 3 session(s), path in 0"),
            "{caveat}"
        );
    }

    /// **Q10's line, and the same rule `never_searching_and_always_missing_do_not_read_the_same`
    /// asserts one method over.**
    ///
    /// D91 moved the cross-repo verdict off `--across-repos` — a flag in no README, no primer and
    /// no banner — and onto the event. That fix had no assertion: replacing the whole of
    /// `crossed_note` with an empty string survived the suite (M23). A number nothing writes when
    /// the mechanism fails is D89's defect; a sentence that vanishes silently is the same defect
    /// one layer out.
    #[test]
    fn never_searching_and_never_crossing_do_not_read_the_same_either() {
        let none = Searches {
            ran: 0,
            answered: 0,
            sessions: 0,
            crossed: 0,
            by_origin: Vec::new(),
            ..Default::default()
        };
        let missed = Searches {
            ran: 5,
            answered: 3,
            sessions: 2,
            crossed: 0,
            by_origin: Vec::new(),
            ..Default::default()
        };
        let hit = Searches {
            ran: 5,
            answered: 3,
            sessions: 2,
            crossed: 2,
            by_origin: Vec::new(),
            ..Default::default()
        };

        assert!(none.crossed_note().contains("no search to observe yet"));
        assert!(
            missed.crossed_note().contains("0 of 5"),
            "{}",
            missed.crossed_note()
        );
        assert!(
            hit.crossed_note().contains("2 of 5"),
            "{}",
            hit.crossed_note()
        );
        // Stated as inequalities rather than three strings: the zero that means "nobody asked"
        // must not render as the zero that means "asked and missed".
        assert_ne!(none.crossed_note(), missed.crossed_note());
        assert_ne!(missed.crossed_note(), hit.crossed_note());

        // **And a fourth zero, which had been rendering as the second** (D148). `missed` above
        // has `shareable: 0` by `Default`, so it is really "asked, and there was nothing in a
        // shared scope for a search to find" — zero by construction. Measured on the real board:
        // 185 notes, all in two project scopes, none shared, against 164 searches. The number was
        // read as a verdict on cross-repo memory three times (Q10 records two, D91 the mechanism)
        // and it never was one.
        let nothing_to_find = Searches {
            shareable: 0,
            ..missed.clone()
        };
        let something_to_find = Searches {
            shareable: 12,
            ..missed.clone()
        };
        assert!(
            nothing_to_find
                .crossed_note()
                .contains("zero by construction"),
            "{}",
            nothing_to_find.crossed_note()
        );
        assert!(
            something_to_find.crossed_note().contains("12 note(s)"),
            "and a real zero names the population it failed against: {}",
            something_to_find.crossed_note()
        );
        assert_ne!(
            nothing_to_find.crossed_note(),
            something_to_find.crossed_note(),
            "a mechanism with nothing to carry must not read like one that carried nothing"
        );
        for s in [&nothing_to_find, &something_to_find] {
            let line = s.crossed_note();
            assert!(
                !line.trim_start().contains("  "),
                "a wrapped literal leaked its indentation: {line:?}"
            );
        }
    }

    /// **A force with nothing to report is left out, and only an absence can assert that.**
    ///
    /// `by_force` exists so "are rules cited more than advice" is answerable, and `FORCES` has
    /// three members while most boards exercise one. The filter keeping 0/0 rows out is
    /// `injected > 0 || cited > 0`, and all four of its mutants survived (M23). The only
    /// assertion on `by_force` anywhere was `forces.contains("rule")` in `memory_e2e.rs`, which
    /// is true whichever way the filter goes — a positive assertion cannot guard a filter whose
    /// job is an omission.
    ///
    /// **Both clauses have to be load-bearing in the fixture, and the second one is the subtle
    /// half.** A force with citations but no injections is reachable: the `cited` query filters
    /// on `force` while its `EXISTS` does not, so a note injected as `advice` and cited after its
    /// force became `rule` counts `rule` 0/1. Without such a row, `cited > 0` never decides
    /// anything and `cited < 0` — always false on a `usize` — is indistinguishable from it.
    #[test]
    fn a_force_with_no_events_is_absent_from_the_split_rather_than_present_as_a_zero() {
        assert!(
            FORCES.len() > 2,
            "the absence below is vacuous unless a force is left out"
        );
        let (_dir, c) = board();
        c.execute_batch(
            "INSERT INTO note_events VALUES ('s','observation','nest','a','injected',10.0,'advice');
             INSERT INTO note_events VALUES ('s','observation','nest','a','cited',11.0,'rule');",
        )
        .expect("stage one injection and a citation under a different force");

        let r = super::receipt(&c, None).expect("receipt");
        assert_eq!(
            r.by_force,
            vec![("rule".to_string(), 0, 1), ("advice".to_string(), 1, 0)],
            "`rule` is carried by its citation alone and `decision` has nothing at all"
        );
        assert!(
            !r.by_force.iter().any(|(f, _, _)| f == FORCE_DECISION),
            "a force the board never used must not appear as a row of zeroes: {:?}",
            r.by_force
        );
    }

    /// **The premise of an equivalent-mutant claim, pinned so the claim cannot rot silently.**
    ///
    /// `lane_caveat`'s first guard has three mutants. Two change the answer on a receipt the
    /// database can actually produce and are killed above. The third — `injected == 0 &&
    /// injected_file != 0` — is equivalent, but only *relative to an invariant*: `injected` is
    /// `count(*)` and `recency_sessions` is `count(DISTINCT session)` over the same rows under
    /// the same predicate, so one is zero exactly when the other is, and the mutant always falls
    /// through to a second guard that returns `None` for the same inputs. Killing it needs a
    /// receipt with `injected == 0` and `recency_sessions > 0`, which no query can return.
    ///
    /// **That invariant lives in two SQL strings and nowhere else.** Change either `WHERE` and
    /// the word "equivalent" in `missed.txt` becomes false with nothing going red — a mutation
    /// report is a claim about the code, and a claim needs its premise asserted like any other.
    #[test]
    fn a_lane_with_no_injections_has_no_sessions_either_and_that_is_the_equivalence() {
        // Only the path lane fires: the recency lane is the empty one.
        let (_dir, c) = board();
        c.execute_batch(
            "INSERT INTO note_events VALUES ('s1','observation','nest','a','injected_file',10.0,'advice');
             INSERT INTO note_events VALUES ('s2','observation','nest','b','injected_file',11.0,'advice');",
        )
        .expect("stage one lane");
        let r = super::receipt(&c, None).expect("receipt");
        assert_eq!((r.injected, r.recency_sessions), (0, 0));
        assert_eq!((r.injected_file, r.path_sessions), (2, 2));

        // And with the lanes swapped, where the two counts differ in value while still agreeing
        // on zero — which is the half that makes this an invariant rather than a coincidence.
        let (_dir2, c2) = board();
        c2.execute_batch(
            "INSERT INTO note_events VALUES ('s1','observation','nest','a','injected',10.0,'advice');
             INSERT INTO note_events VALUES ('s1','observation','nest','b','injected',11.0,'advice');",
        )
        .expect("stage the other lane");
        let r2 = super::receipt(&c2, None).expect("receipt");
        assert_eq!(
            (r2.injected, r2.recency_sessions),
            (2, 1),
            "count(*) and count(DISTINCT session) differ in value and agree on zero"
        );
        assert_eq!((r2.injected_file, r2.path_sessions), (0, 0));
    }

    /// **The fourth state, and the two zeroes that used to read the same** (D95).
    ///
    /// `TooEarly` says "needs 30 more session(s)" whether twenty-nine are coming or none can. The
    /// distinction is not cosmetic here: `note_events` is keyed
    /// `(session, kind, scope, slug, event)`, so a session injected before the window opened
    /// writes no row when re-injected, and this machine starts no new sessions for days at a time
    /// (M24). Same shape as D89 one level up — an instrument silent on its unhappy path reports
    /// "cannot arrive" as "not yet".
    #[test]
    fn a_window_nothing_can_enter_does_not_read_like_one_that_is_filling() {
        let empty = receipt(0, 0, 0, 0);
        let filling = receipt(3, 40, 5, 0);

        let stalled = empty
            .arrival_note(Some(1.0))
            .expect("zero arrivals is the case this exists for");
        let moving = filling
            .arrival_note(Some(1.0))
            .expect("a floor not yet met still needs its rate shown");
        assert_ne!(
            stalled, moving,
            "'nobody arrived' and 'three arrived' must not print the same sentence"
        );
        assert!(
            stalled.contains("unreachable here rather than unreached"),
            "{stalled}"
        );
        // **Both sentences wrap in the source, and a continuation that keeps its indentation
        // renders a run of spaces mid-sentence.** That shipped once here and every `contains`
        // above still passed, because each needle happened to sit on one side of the damage.
        // Asserting the class rather than the instance: a rendered line has no double space.
        for s in [&stalled, &moving] {
            assert!(
                !s.contains("  "),
                "a wrapped literal leaked its indentation: {s:?}"
            );
        }
        assert!(moving.contains("3 of 30 session(s)"), "{moving}");
    }

    /// `reach` counts the arrivals the layer *could* have spoken to, against the board.
    ///
    /// **The renderer test below could not see this and passed anyway.** It builds `Reach` by
    /// hand, so the query that decides `in_scope` was unguarded: relaxing the filter to accept
    /// every arrival left the whole suite green. That is M17's shape — a test aimed at the right
    /// rule, one layer above where the rule lives — and it is why this one drives the database.
    ///
    /// The shared-scope row is the one that is easy to get wrong. `visible_scopes` gives a
    /// session its own project **plus** any `#topic` and `@@`, so a single note in a shared scope
    /// makes every arrival in-scope, however many projects there are.
    #[test]
    fn reach_counts_arrivals_the_corpus_could_have_reached() {
        let (_dir, conn) = board();
        // Long after every arrival, so none is young enough for its age to decide anything.
        const LATER: f64 = 10_000.0;
        let note = |scope: &str, kind: &str| {
            conn.execute(
                "INSERT INTO notes (slug, kind, scope, vault_path, title, status, created,
                                    mtime, indexed_at)
                 VALUES (?1, ?2, ?3, ?1, 't', ?4, 1.0, 1.0, 1.0)",
                params![format!("{scope}-{kind}"), kind, scope, ACTIVE],
            )
            .expect("insert note");
        };
        // **Seen again after the refresh interval, so every arrival here is a session.** This
        // fixture wrote `last_seen = first_seen` until M80, which is exactly the row
        // `is_fleeting` excludes — so once that rule existed, these assertions would have gone on
        // passing about scope while measuring nothing but the exclusion.
        let arrival = |id: &str, project: &str, at: f64| {
            conn.execute(
                "INSERT INTO agents (id, name, project, cwd, pid, first_seen, last_seen)
                 VALUES (?1, ?1, ?2, '/tmp', NULL, ?3, ?4)",
                params![id, project, at, at + crate::identity::ROSTER_REFRESH_SECS],
            )
            .expect("insert agent");
        };

        // Three arrivals after the window, one before it.
        arrival("a", "nest", 100.0);
        arrival("b", "nest", 100.0);
        arrival("c", "elsewhere", 100.0);
        arrival("old", "nest", 1.0);

        // Nothing in the corpus: everything arrived, nothing was reachable.
        assert_eq!(
            reach(&conn, 50.0, LATER).expect("reach"),
            Reach {
                arrived: 3,
                in_scope: 0,
                fleeting: 0,
            },
            "the window excludes the earlier arrival, and an empty corpus reaches nobody"
        );

        // A note in one project reaches that project's arrivals only.
        note("nest", OBSERVATION);
        assert_eq!(
            reach(&conn, 50.0, LATER).expect("reach"),
            Reach {
                arrived: 3,
                in_scope: 2,
                fleeting: 0,
            }
        );

        // A non-injectable kind is not something a session can be injected with, so it must not
        // make an arrival count as reachable — the same partition `INJECTABLE` enforces (D86).
        note("elsewhere", CAPTURE);
        assert_eq!(
            reach(&conn, 50.0, LATER).expect("reach"),
            Reach {
                arrived: 3,
                in_scope: 2,
                fleeting: 0,
            },
            "a capture is never injected, so it reaches nobody"
        );

        // One note in a shared scope is visible from every project at once.
        note("#rust", DECISION);
        assert_eq!(
            reach(&conn, 50.0, LATER).expect("reach"),
            Reach {
                arrived: 3,
                in_scope: 3,
                fleeting: 0,
            },
            "a `#topic` note is in every session's visible scopes"
        );
    }

    /// Reach says how many sessions the layer *could* have reached, beside how many it did.
    ///
    /// **`6 of 30` reads as "young" and the honest reading is "narrow"** (D148). Measured on the
    /// real board: 49 sessions arrived over the window, 13 were in a scope holding any note, 6
    /// were injected into. Without this line the other 36 are invisible, and D59's floor looks
    /// one fifth met rather than calibrated against a population this machine does not produce.
    ///
    /// The double-space assertion is the sibling of `arrival_note`'s and is here for the same
    /// reason: this sentence wraps in the source, and the first version of it shipped with a run
    /// of eighteen spaces mid-sentence that every `contains` straddled (M24). It was caught by
    /// reading real output, which is the third source of truth and the only one that sees it.
    #[test]
    fn reach_reports_the_sessions_the_layer_could_never_have_reached() {
        // Silent where it would be noise: nothing arrived, so there is no reach to report and a
        // `0 of 0` would read as a finding rather than an absence (D89 cuts both ways).
        assert_eq!(
            Reach {
                arrived: 0,
                in_scope: 0,
                fleeting: 0,
            }
            .note(),
            None
        );

        let line = Reach {
            arrived: 49,
            in_scope: 13,
            fleeting: 0,
        }
        .note()
        .expect("something arrived, so there is something to say");
        assert!(line.contains("49 session(s) that arrived"), "{line}");
        assert!(line.contains("13 were in a scope"), "{line}");
        assert!(
            !line.contains("  "),
            "a wrapped literal leaked its indentation: {line:?}"
        );
        crate::assert_rendered_shape("reach note", &line);

        // The two numbers are distinguishable, so a reader cannot mistake one for the other —
        // the failure the claims listing had when two unrelated counts both read 42.
        let equal = Reach {
            arrived: 5,
            in_scope: 5,
            fleeting: 0,
        }
        .note()
        .expect("arrived");
        assert!(equal.contains("5 session(s) that arrived"), "{equal}");
        assert!(equal.contains("5 were in a scope"), "{equal}");
    }

    /// A registration is fleeting only when nothing about it was a session, and each way of being
    /// one is its own row.
    ///
    /// **A presence row, then one row per condition flipped**, so deleting any of the three
    /// reddens the row that names it (M27). The boundaries are where a relaxed operator survives:
    /// `>=` against `>` on the age, and the half-open span. Built from the roster's interval
    /// rather than from [`FLEETING_AFTER_SECS`], or a change to the derivation would move every
    /// row with it and this table would agree with whatever it became.
    #[test]
    fn a_registration_is_fleeting_only_when_nothing_about_it_was_a_session() {
        let r = crate::identity::ROSTER_REFRESH_SECS;
        const NOW: f64 = 10_000.0;
        let old = NOW - 2.0 * r - 1.0;
        let edge = NOW - 2.0 * r;
        let young = edge + 1.0;
        // (what the row is, first_seen, last_seen, injected, fleeting)
        let rows = [
            (
                "written once, long ago, never injected",
                old,
                old,
                false,
                true,
            ),
            (
                "written twice inside the first interval",
                old,
                old + r - 1.0,
                false,
                true,
            ),
            (
                "written again after the first interval",
                old,
                old + r,
                false,
                false,
            ),
            (
                "injected into, then quiet: a session left idle",
                old,
                old,
                true,
                false,
            ),
            (
                "young enough that it may yet be refreshed",
                young,
                young,
                false,
                false,
            ),
            ("exactly old enough", edge, edge, false, true),
            (
                "a clock that ran backwards between writes",
                old,
                old - 1.0,
                false,
                false,
            ),
        ];
        for (what, first, last, injected, want) in rows {
            assert_eq!(is_fleeting(first, last, NOW, injected), want, "{what}");
        }
    }

    /// `reach` holds fleeting registrations out of both counts and publishes how many, against
    /// the board.
    ///
    /// **Both injection lanes have a row**, because the exclusion's escape is "was injected into",
    /// and a session reached only before a file is as much a session as one reached at its start.
    /// Narrowing the query to either lane reddens. The out-of-scope phantom is what proves
    /// `in_scope` is counted over sessions rather than over every registration.
    #[test]
    fn reach_holds_fleeting_registrations_out_of_both_counts_and_says_how_many() {
        let (_dir, conn) = board();
        const NOW: f64 = 10_000.0;
        let r = crate::identity::ROSTER_REFRESH_SECS;
        conn.execute(
            "INSERT INTO notes (slug, kind, scope, vault_path, title, status, created, mtime,
                                indexed_at)
             VALUES ('n', ?1, 'nest', 'n', 't', ?2, 1.0, 1.0, 1.0)",
            params![OBSERVATION, ACTIVE],
        )
        .expect("insert note");
        let row = |id: &str, project: &str, first: f64, last: f64| {
            conn.execute(
                "INSERT INTO agents (id, name, project, cwd, pid, first_seen, last_seen)
                 VALUES (?1, ?1, ?2, '/tmp', NULL, ?3, ?4)",
                params![id, project, first, last],
            )
            .expect("insert agent");
        };
        let inject = |id: &str, source: Source| {
            conn.execute(
                "INSERT INTO note_events (session, kind, scope, slug, event, ts)
                 VALUES (?1, ?2, 'nest', 'n', ?3, 101.0)",
                params![id, OBSERVATION, source.event()],
            )
            .expect("insert injection");
        };

        row("worked", "nest", 100.0, 100.0 + r);
        row("phantom-here", "nest", 100.0, 100.0);
        row("phantom-there", "elsewhere", 100.0, 100.0);
        row("idle", "nest", 100.0, 100.0);
        inject("idle", Source::Session);
        row("reading", "nest", 100.0, 100.0);
        inject("reading", Source::File);
        row("just-started", "elsewhere", NOW - 1.0, NOW - 1.0);

        assert_eq!(
            reach(&conn, 50.0, NOW).expect("reach"),
            Reach {
                arrived: 4,
                in_scope: 3,
                fleeting: 2,
            },
            "two phantoms held out; an injected session counts whichever lane reached it, and a \
             session in its first minutes has not had the chance to be anything else"
        );
    }

    /// The exclusion is disclosed exactly when something was excluded.
    #[test]
    fn the_fleeting_note_fires_only_when_something_was_held_out() {
        let note = |fleeting| {
            Reach {
                arrived: 0,
                in_scope: 0,
                fleeting,
            }
            .fleeting_note()
        };
        for (n, fires) in [(0, false), (1, true), (66, true)] {
            assert_eq!(note(n).is_some(), fires, "{n} held out");
        }
        let line = note(66).expect("something was held out");
        assert!(line.contains("66 registration(s)"), "{line}");
        // The duration is rendered from the roster's interval, and this pins what it renders to:
        // a change to either constant has to be read in this sentence, not merely compiled.
        assert!(line.contains("2 minutes"), "{line}");
        assert!(
            !line.contains("  "),
            "a wrapped literal leaked its indentation: {line:?}"
        );
        crate::assert_rendered_shape("fleeting note", &line);
    }

    /// Silent in both cases where it would be noise, because a caveat on every receipt is one
    /// nobody reads by the third time — `lane_caveat`'s rule, applied to its neighbour.
    #[test]
    fn the_arrival_note_is_silent_over_all_time_and_once_the_floor_is_met() {
        assert_eq!(
            receipt(0, 0, 0, 0).arrival_note(None),
            None,
            "over all time there is no window to enter, so arrival means nothing"
        );
        assert_eq!(
            receipt(VERDICT_MIN_SESSIONS, 60, 9, 0).arrival_note(Some(1.0)),
            None,
            "the floor is met; the rate it was reached at is no longer the reader's problem"
        );
        assert!(
            receipt(VERDICT_MIN_SESSIONS - 1, 60, 9, 0)
                .arrival_note(Some(1.0))
                .is_some(),
            "and one short of it still is"
        );
    }
}

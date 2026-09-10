//! Why the hooks are not doing what you think they are doing.
//!
//! **This project's failures are silences, and its longest-running one is operational rather than
//! in the code.** `cargo install` writes `~/.cargo/bin/amb`; the hooks in `~/.claude/settings.json`
//! invoke whatever path they were installed with — on this machine `~/.local/bin/amb`. After a
//! schema change, manual `amb` commands work perfectly while **every hook on the machine fails
//! silently**, which is precisely why it goes unnoticed. Observed four times. D56 built the
//! fingerprint that makes the comparison possible; until now nothing performed the comparison.
//!
//! D69 added a second instance of the same shape from the other side: `amb install --memory`
//! used to describe the *complete* desired hook state, so a later `amb install` for an unrelated
//! mode change removed all three memory entries, and D59 spent weeks accumulating withdrawal
//! evidence about a feature that was switched off. The default now preserves them and
//! `--no-memory` is the explicit removal, so this check reports a state that is reached
//! deliberately rather than one an unrelated command caused. [`crate::hooks::HookState`] answers
//! that one — but it
//! cannot answer the stale-binary one, because a stale binary is still "ours" by
//! [`crate::hooks::command_is_ours`], which matches the file name and never the path (D28).
//!
//! # Shape
//!
//! Every decision here is a pure function over facts someone else gathered, because the facts are
//! the untestable part: a settings file, a subprocess, a clock. [`gather`] is the only thing that
//! touches the world, and it is deliberately dull.

use crate::db;
use crate::hooks;
use crate::version;
use serde_json::{Value, json};
use std::path::Path;

/// How bad a finding is.
///
/// Three levels rather than a boolean, because "I could not tell" is a real answer and must not
/// be rendered as either good news or bad. D69 made the same distinction for `HookState::Unknown`
/// and for the same reason: an unreadable settings file is not evidence that anything is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Ok,
    /// Something is off but the tool still works, or the answer is unknown.
    Warn,
    /// Something is broken now, silently.
    Bad,
}

impl Health {
    /// The marker a human scans for down the left-hand column.
    pub fn glyph(self) -> &'static str {
        match self {
            Health::Ok => "ok  ",
            Health::Warn => "warn",
            Health::Bad => "BAD ",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Warn => "warn",
            Health::Bad => "bad",
        }
    }
}

/// One question asked and answered.
#[derive(Debug, Clone)]
pub struct Check {
    pub name: &'static str,
    pub health: Health,
    pub detail: String,
}

impl Check {
    fn new(name: &'static str, health: Health, detail: impl Into<String>) -> Self {
        Check {
            name,
            health,
            detail: detail.into(),
        }
    }
}

/// Everything `doctor` found, in the order a reader should meet it.
#[derive(Debug, Clone)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    /// The worst health in the report — the verdict `--json` reports as `worst`. It is never an
    /// exit code: `amb doctor` always exits 0 (D73), so a script reads this field, not `$?`.
    pub fn worst(&self) -> Health {
        if self.checks.iter().any(|c| c.health == Health::Bad) {
            Health::Bad
        } else if self.checks.iter().any(|c| c.health == Health::Warn) {
            Health::Warn
        } else {
            Health::Ok
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "worst": self.worst().as_str(),
            "checks": self.checks.iter().map(|c| json!({
                "name": c.name,
                "health": c.health.as_str(),
                "detail": c.detail,
            })).collect::<Vec<_>>(),
        })
    }
}

/// What a hook entry points at, and what that binary says it is.
///
/// `banner` is `None` when the executable could not be run at all — missing, or not executable.
/// That is a distinct and worse condition than a mismatch: the hook is not merely stale, it is
/// dead, and every session on the machine is invoking something that cannot start.
#[derive(Debug, Clone)]
pub struct HookBinary {
    pub event: String,
    pub exe: String,
    pub banner: Option<String>,
}

/// Do the binaries the hooks invoke match the one that is running?
///
/// **The check this command exists for.** Compared on D56's fingerprint rather than on the path,
/// because two paths are not a problem — `~/.local/bin/amb` being a *copy* of the current build is
/// the intended arrangement — and one path is not a guarantee either. The fingerprint is the only
/// thing that answers the question actually being asked.
pub fn build_check(running: &str, hooks: &[HookBinary]) -> Check {
    if hooks.is_empty() {
        return Check::new(
            "binary",
            Health::Warn,
            "no amb hooks are installed, so nothing is delivered automatically — `amb install`",
        );
    }
    let dead: Vec<&HookBinary> = hooks.iter().filter(|h| h.banner.is_none()).collect();
    if let Some(h) = dead.first() {
        return Check::new(
            "binary",
            Health::Bad,
            format!(
                "the {} hook invokes {} and it could not be run at all — every session on this \
                 machine is calling a binary that does not start",
                h.event, h.exe
            ),
        );
    }
    let stale: Vec<&HookBinary> = hooks
        .iter()
        .filter(|h| h.banner.as_deref().is_some_and(|b| b != running))
        .collect();
    match stale.first() {
        None => Check::new(
            "binary",
            Health::Ok,
            format!("every hook runs this build — {running}"),
        ),
        Some(h) => Check::new(
            "binary",
            Health::Bad,
            format!(
                "the {} hook runs {}\n         which reports  {}\n         but this build is  \
                 {}\n         Manual commands work and every hook is stale. Run tools/install.sh \
                 from the amb checkout — or by hand: rm {} && cp \"$(command -v amb)\" {}\n         \
                 (rm first: an in-place cp onto a cached signature leaves macOS killing the copy)",
                h.event,
                h.exe,
                h.banner.as_deref().unwrap_or("?"),
                running,
                h.exe,
                h.exe
            ),
        ),
    }
}

/// Does the board on disk match the schema this binary knows?
///
/// A board *newer* than the binary is the stale-binary failure seen from the board's side, and it
/// is the one D58 already breaks silence for. A board older is ordinary — the next open migrates
/// it — so it is not a finding.
pub fn schema_check(board: Option<i64>, binary: i64, exists: bool) -> Check {
    match board {
        // **The board is present but its version is unknown** — the open failed for a reason other
        // than a version mismatch (a corrupt or locked board, or a `DirtyMigration` refusal, D141).
        // Without `exists` this rendered as "no board yet" beside a `size` row measuring the same
        // file — the conservation invariant's own violation, one arm below the fix that added it,
        // and reachable by the guard D141 introduced. "No board yet" is now unrepresentable while
        // the file exists.
        None if exists => Check::new(
            "schema",
            Health::Warn,
            "the board exists but this build could not open it — run the command that failed to \
             see why",
        ),
        None => Check::new(
            "schema",
            Health::Ok,
            "no board yet; one is created on first use",
        ),
        Some(v) if v > binary => Check::new(
            "schema",
            Health::Bad,
            format!(
                "the board is at schema {v} and this binary knows {binary} — it was written by a \
                 newer amb. Every hook running this build is failing"
            ),
        ),
        Some(v) if v < binary => Check::new(
            "schema",
            Health::Ok,
            format!("board at schema {v}; the next open migrates it to {binary}"),
        ),
        Some(v) => Check::new(
            "schema",
            Health::Ok,
            format!("board and binary agree at {v}"),
        ),
    }
}

/// Report a host policy that suppresses delivery.
///
/// **`ok` on the default rather than silence, unlike the advisory lines elsewhere in this file.**
/// Every other row here is printed at every health, because `doctor`'s contract is a complete
/// list of what could be wrong — a check that vanishes when it passes cannot be distinguished
/// from one that was never run, which is D89's rule on the surface built to answer it.
fn inbound_check(policy: hooks::InboundPolicy) -> Check {
    match policy {
        hooks::InboundPolicy::Accept => Check::new(
            "inbound",
            Health::Ok,
            "the host delivers mail from other sessions".to_string(),
        ),
        hooks::InboundPolicy::Hold => Check::new(
            "inbound",
            Health::Warn,
            "`crossSessionInbound` is `hold`: mail is announced as a single line and not \
             delivered. `amb inbox` still shows everything."
                .to_string(),
        ),
        hooks::InboundPolicy::Refuse => Check::new(
            "inbound",
            Health::Warn,
            "`crossSessionInbound` is `refuse`: no mail is put in front of this session at all, \
             and that is what you asked for. Nothing is lost — `amb inbox` shows it. Set it to \
             `accept` to resume delivery."
                .to_string(),
        ),
    }
}

/// `amb` hooks the platform will run more than once per event.
///
/// **The row D77 could have used and did not have.** Duplicated hooks make every injection happen
/// twice and count once — `note_events` is keyed so a second injection into one session writes no
/// row — so the cost doubles while the denominator does not, and D59's citation ratio improves for
/// free. Invisible, and in the flattering direction.
///
/// Pure, over what [`crate::hooks::duplicate_hooks`] found, so both halves are testable apart.
pub fn duplicate_check(dupes: &[hooks::DuplicateHook]) -> Check {
    if dupes.is_empty() {
        return Check::new(
            "hook dupes",
            Health::Ok,
            "no amb hook is registered in more than one settings scope",
        );
    }
    // `Bad`, not `Warn`: this one silently corrupts the number D59's withdrawal is read off, and
    // a stale binary — the other `Bad` here — is no worse.
    let detail = dupes
        .iter()
        .map(|d| {
            format!(
                "{} runs {}x ({})",
                d.event,
                d.sources.len(),
                d.sources.join(" + ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Check::new(
        "hook dupes",
        Health::Bad,
        format!(
            "{detail} — each fires every time, so injections cost double and count once, \
             flattering D59's ratio (D77). Remove the entry from all but one scope"
        ),
    )
}

/// The storage engine this build carries, and whether it is past the fix that matters.
///
/// **Pure, and takes the version rather than reading it, so the boundary cases are testable.**
/// [`gather`] passes `crate::version::sqlite()`.
///
/// The floor is 3.51.3, where the WAL-reset bug was fixed after fourteen years. It matters here
/// more than in most SQLite applications because the trigger is amb's normal operating condition —
/// several unrelated processes writing or checkpointing one WAL file at once — and the symptom is
/// a committed write that later transactions cannot see, raising no error. A lost message and an
/// empty inbox look identical.
///
/// An unparseable version is a warning rather than a failure: the board still works, and refusing
/// to report anything because the string had an unexpected shape would be worse than saying so.
pub fn sqlite_check(version: &str) -> Check {
    /// 3.51.3 in SQLite's own encoding: major*1e6 + minor*1e3 + patch.
    const WAL_RESET_FIXED_IN: u32 = 3_051_003;

    let parts: Vec<u32> = version.split('.').filter_map(|p| p.parse().ok()).collect();
    if parts.len() != 3 {
        return Check::new(
            "sqlite",
            Health::Warn,
            format!("bundled sqlite reports {version:?}, which is not major.minor.patch"),
        );
    }
    let n = parts[0] * 1_000_000 + parts[1] * 1_000 + parts[2];
    if n < WAL_RESET_FIXED_IN {
        return Check::new(
            "sqlite",
            Health::Bad,
            format!(
                "bundled sqlite {version} predates the WAL-reset fix in 3.51.3 — under concurrent \
                 processes a committed write can become invisible to later reads with no error. \
                 Update libsqlite3-sys"
            ),
        );
    }
    Check::new(
        "sqlite",
        Health::Ok,
        format!("bundled sqlite {version}, past the 3.51.3 WAL-reset fix"),
    )
}

/// Has a delivery surface actually produced an event recently, or is it merely installed?
///
/// **Installed is three of the four conditions.** `doctor` can see that an entry exists, points at
/// the right binary and has the right shape; whether the event ever *arrives* is a fourth thing,
/// and it is the one D69's uninstall was invisible to. A `PreToolUse` entry installed this morning
/// whose last event is two days old is visibly not firing.
///
/// **Silence is not automatically a fault**, which is why an absent last-event is only a warning
/// and names the ambiguity. `amb`'s own `PreToolUse` memory hook matches `Read|Edit|Write|
/// NotebookEdit`, so a session that reads files through `Bash` produces none of these events by
/// construction — the lane is not broken, it was never invoked.
pub fn freshness_check(name: &'static str, last: Option<f64>, now: f64, installed: bool) -> Check {
    if !installed {
        return Check::new(name, Health::Warn, "not installed, so nothing can arrive");
    }
    match last {
        None => Check::new(
            name,
            Health::Warn,
            "installed, but no event has ever been recorded — either it has not fired yet or it \
             is not firing",
        ),
        Some(ts) => {
            let hours = (now - ts) / 3600.0;
            let age = if hours < 1.0 {
                format!("{:.0} minute(s) ago", (now - ts) / 60.0)
            } else if hours < 48.0 {
                format!("{hours:.1} hour(s) ago")
            } else {
                format!("{:.1} day(s) ago", hours / 24.0)
            };
            // Deliberately never `Bad`. A quiet lane is normal — see the doc comment — and a
            // doctor that cries about ordinary silence is a doctor nobody runs.
            let health = if hours > 168.0 {
                Health::Warn
            } else {
                Health::Ok
            };
            Check::new(name, health, format!("last event {age}"))
        }
    }
}

/// One delivery lane's freshness row.
///
/// **`freshness_check` alone would reintroduce the defect this row exists to remove.** Its
/// "no event has ever been recorded — either it has not fired yet or it is not firing" is honest
/// for a lane that is *always* eligible: every session starts and every turn ends, so silence
/// there really is suspicious. The mid-turn lane is eligible only when someone sends `--urgent`,
/// and 3 of 47 messages did in the two days after D143. Printing the same sentence over a board
/// nobody has ever sent urgent mail to would be D91's zero by construction — the reading this
/// whole change exists to remove — arriving through its own fix. Publishing the population
/// beside the number is D148's remedy, applied to the instrument that motivated it.
///
/// Five outcomes, each its own sentence, where there used to be one row over both lanes. The
/// argument list is long because every one of them is a *different truth*, and collapsing any
/// two is the failure being repaired.
pub fn lane_check(
    lane: crate::messages::Lane,
    last: Option<f64>,
    now: f64,
    installed: bool,
    pre_ledger: i64,
    urgent_sent: i64,
) -> Check {
    use crate::messages::Lane;
    let name = lane.check_name();
    // Not installed, or it has demonstrably fired: `freshness_check` already says both well.
    if !installed || last.is_some() {
        return freshness_check(name, last, now, installed);
    }
    // Installed, and nothing is attributed to this lane. Three different reasons, and before
    // schema 18 every one of them printed the same row.
    if pre_ledger > 0 {
        return Check::new(
            name,
            Health::Ok,
            format!(
                "installed; nothing attributed to this lane yet — {pre_ledger} earlier \
                 delivery(s) predate the lane ledger (schema 18) and belong to neither"
            ),
        );
    }
    match lane {
        // A board nobody has sent urgent mail to. The lane cannot have fired, and saying so is
        // not the same as saying it is broken (D91).
        Lane::Urgent if urgent_sent == 0 => Check::new(
            name,
            Health::Ok,
            "installed; no urgent mail has ever been sent here, so nothing could have fired it \
             — zero by construction, not a verdict",
        ),
        // Urgent mail exists and none of it is recorded as arriving mid-turn. **Warn, not Bad,
        // and the second clause is a real alternative rather than hedging**: `undelivered` only
        // offers mail that has been offered zero times, so a session whose turn ended before its
        // next tool call had its urgent mail taken legitimately by the sweep. Nothing records
        // whether the mid-turn lane ever had the opportunity, so this row reports a suspicion
        // with its confound named, which is the most an honest instrument can do here.
        Lane::Urgent => Check::new(
            name,
            Health::Warn,
            format!(
                "installed, and {urgent_sent} urgent message(s) exist, but none is recorded as \
                 delivered mid-turn — either the lane is not firing, or the turn boundary \
                 reached them first"
            ),
        ),
        Lane::Sweep => freshness_check(name, last, now, installed),
    }
}

/// Is the board somewhere SQLite can actually be trusted?
///
/// Reuses [`db::guard_location`] rather than re-deriving the rule, so `doctor` cannot disagree
/// with what `open` will do — the failure mode where a diagnostic passes and the tool still
/// refuses.
pub fn location_check(path: &std::path::Path) -> Check {
    match db::guard_location(path) {
        Ok(()) => Check::new("board", Health::Ok, format!("{}", path.display())),
        Err(e) => Check::new("board", Health::Bad, e.to_string()),
    }
}

/// Whether any user-added vendor manifest was refused, and which.
///
/// **A refused manifest is otherwise a silence, and a loud one is the point** (D111): the loader
/// collects rather than raises, because it runs on the hook path where nothing may fail (D9), so
/// this is the only surface that ever says a file was ignored. A person who wrote
/// `~/.config/amb/vendors/copilot.json` and typoed a key would otherwise see `amb install
/// --vendor copilot-cli` report an unknown vendor, with the actual reason nowhere.
pub fn vendors_check(problems: &[crate::vendors::Problem], loaded: usize) -> Check {
    if problems.is_empty() {
        return Check::new(
            "vendors",
            Health::Ok,
            format!(
                "{loaded} vendor(s) available: {}{}",
                // **`Vendor::label` had no production reader at all until this line**, and
                // `find_unread_fields.py` could not see it: the script counts a field by *name*
                // across the whole corpus, so `hooks::label_of` and `Nearness::label()` scored it
                // `reads=7` while every real mention was in `mod tests`. A false clean on the one
                // gate check whose whole job is unread fields — D39 and D45's defect, arriving
                // through the instrument built to catch it.
                crate::vendors::all()
                    .iter()
                    .map(|v| v.label)
                    .collect::<Vec<_>>()
                    .join(", "),
                match loaded.saturating_sub(crate::vendors::VENDORS.len()) {
                    0 => String::new(),
                    n => format!(" — {n} from ~/.config/amb/vendors"),
                }
            ),
        );
    }
    let detail = problems
        .iter()
        .map(|p| format!("{}: {}", p.file, p.detail))
        .collect::<Vec<_>>()
        .join("\n         ");
    Check::new(
        "vendors",
        Health::Warn,
        format!("{} manifest(s) ignored\n         {detail}", problems.len()),
    )
}

/// How big the board is, against the size D83 says to build pruning at.
///
/// **Three files, not one, and that is not pedantry.** In WAL mode the `-wal` sidecar holds
/// committed transactions the main file does not yet contain, so `metadata(path)` alone understates
/// a busy board. This project measured the consequence from the other side: the main file's own
/// bytes change under concurrent *readers*, because a read updates `-shm` and can trigger a
/// checkpoint (M32). Disk footprint is what "the board passes 50 MB" means to a person, so the
/// sidecars are summed rather than ignored.
///
/// Fires **at** the threshold and not one byte past it. A strict `>` would make the number D83
/// actually names the last value that does *not* trigger, which reads wrong to everyone who has
/// only read the decision.
///
/// # This guard is on bytes, and for a while the constraint that bound was tokens
///
/// **Asked and answered rather than left standing** (D137). On 2026-09-06 this check printed
/// `ok  2.3 MB of the 50 MB at which D83 builds pruning` — 4.6% of its threshold — beside an
/// `amb inbox` costing 66,500 tokens and an `amb claims --all --json` costing 41,300. The guard
/// was not wrong about bytes; it was standing where a reader would look for a guard that did not
/// exist, which is the shape D95 names: a stated condition that cannot fire on the thing going
/// wrong.
///
/// **A token-aware check was designed and is deliberately not built.** The renderers are now
/// capped, so the quantity is bounded by construction — `INBOX_MAX_RENDERED` × the body preview,
/// and `claims::MAX_LISTED` rows — and an instrument watching a bounded quantity is the ceremony
/// D45 and D51 record this project shipping twice. The cap is the guard; a second number
/// reporting that the cap held would only ever say yes.
///
/// **What is genuinely still unbounded, named rather than implied.** `amb inbox --json` returns
/// 25 *whole* bodies, because D137 refused to truncate a field a parser reads. A body is bounded
/// at 100,000 characters by D106, so the tail is 25 × that — reachable only by a board of
/// 25 near-maximal messages, and `--limit` is the answer if one ever appears. If that becomes a
/// real board rather than an arithmetic one, the instrument to build watches *bodies*, not the
/// file, and this paragraph is the record that the question was asked here first.
pub fn size_check(bytes: u64) -> Check {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    let limit = db::PRUNE_AT_BYTES as f64 / (1024.0 * 1024.0);
    if bytes >= db::PRUNE_AT_BYTES {
        Check::new(
            "size",
            Health::Warn,
            format!(
                "{mb:.1} MB — past D83's {limit:.0} MB. Build pruning, and prune `messages` \
                 bodies before the ledger: the ledger is the only record that a session was \
                 shown a note"
            ),
        )
    } else {
        Check::new(
            "size",
            Health::Ok,
            format!("{mb:.1} MB of the {limit:.0} MB at which D83 builds pruning"),
        )
    }
}

/// What the probe was able to say.
///
/// Three named verdicts rather than the `Option<Option<String>>` an earlier form took — the
/// nesting encoded these positionally, its own test had to write `integrity_check(Some(None))`
/// for "healthy", and the caller composed two different failure sources into one unlabelled
/// shape.
pub enum Integrity {
    /// The probe never answered — the board did not open, or `quick_check` itself errored. A
    /// `Warn`, not a `Bad`: when the cause is the board, the schema line beside this reports
    /// the opening failure in its own terms.
    CouldNotRun,
    Passed,
    Failed(String),
}

impl Integrity {
    /// Every shape the probe hands back, named in one place. `None` is "the board never
    /// opened"; `Some(Err(_))` is "`quick_check` itself failed" — different causes, one honest
    /// verdict, because the schema line beside it reports an opening failure in its own terms.
    /// This match used to live inline in [`gather`], where nothing tested it (D78's pull).
    fn from_probe(probe: Option<crate::error::Result<Option<String>>>) -> Self {
        match probe {
            None | Some(Err(_)) => Integrity::CouldNotRun,
            Some(Ok(None)) => Integrity::Passed,
            Some(Ok(Some(err))) => Integrity::Failed(err),
        }
    }
}

/// Whether SQLite's own consistency check passed, and what to do when it did not.
///
/// **A corrupted board previously had no way to say so** — no `quick_check` ran anywhere, so
/// corruption surfaced as whatever query failed first, usually inside a hook that swallows
/// errors by contract (D9). `quick_check` rather than `integrity_check`: it skips the
/// index-content verification, which keeps doctor quick on a D83-sized board, and what it can
/// miss there is repaired by `REINDEX`, not lost.
pub fn integrity_check(finding: Integrity) -> Check {
    match finding {
        Integrity::CouldNotRun => Check::new(
            "integrity",
            Health::Warn,
            "quick_check could not run — if the board did not open, the schema line says why",
        ),
        Integrity::Passed => Check::new("integrity", Health::Ok, "quick_check passed"),
        Integrity::Failed(ref err) => Check::new(
            "integrity",
            Health::Bad,
            format!(
                "quick_check: {err} — the board is corrupt. It is the disposable half (D15): \
                 delete board.db and its sidecars, and no note is lost (D34)"
            ),
        ),
    }
}

/// The vault line, which was an unconditional `Ok` printing only the path.
///
/// The asymmetry this repairs: the *disposable* board is guarded against synced volumes and
/// checked for size, while the *irreplaceable* vault had no existence check at all — a typo'd
/// `AMB_VAULT` reported healthy while every observe failed and recall answered empty (audit
/// round two).
///
/// `notes` is `None` when the path is not a directory. One parameter rather than an `is_dir`
/// flag beside a count: the pair let a caller assert a note count for a vault that does not
/// exist, and made the caller walk the vault even when the verdict could not use the number.
pub fn vault_check(path: &std::path::Path, notes: Option<usize>, loose: usize) -> Check {
    if let Some(notes) = notes {
        if loose > 0 {
            return Check::new(
                "vault",
                Health::Warn,
                format!(
                    "{} — {} note(s), {} of them or their directories readable by other users on \
                     this machine. A note's filename is its title, so this leaks titles even \
                     where the note itself is 0600. Fix with `chmod -R go-rwx {}` — amb narrows \
                     what it creates and never what it did not (D31), so an existing vault stays \
                     as you left it",
                    path.display(),
                    notes,
                    loose,
                    path.display()
                ),
            );
        }
        Check::new(
            "vault",
            Health::Ok,
            format!(
                "{} — {} note(s), owner-only, and the half worth backing up: the board is \
                 disposable (D15), this is not (D34)",
                path.display(),
                notes
            ),
        )
    } else {
        Check::new(
            "vault",
            Health::Bad,
            format!(
                "AMB_VAULT names {} and no directory is there — observe will fail and recall \
                 answers empty",
                path.display()
            ),
        )
    }
}

/// Vault entries any other user on this machine can reach — directories and notes alike.
///
/// **Both halves failed, differently, and only one is fixed going forward.** `write_private` has
/// set 0600 on a note since before the repository was published; the directory holding it was left
/// at the process umask until `memory::create_dir_private`. So a vault that predates that fix has
/// 0755 directories, and a 0755 directory over 0600 notes still leaks: other users cannot read a
/// note but can list its *filename*, and filenames are slugified note titles.
///
/// **This reports and never repairs, which is the whole reason it exists.**
/// `create_dir_private` narrows only what it creates (D31), so merely using `amb` never fixes a
/// vault that was already loose — the fix is forward-only and silent about the past. That is the
/// shape D94 records for the stale hook binary: detection and repair are different features, and
/// shipping the repair without the detection leaves the existing case invisible forever.
///
/// `symlink_metadata`, not `metadata`: a symlink out of the vault is not ours to judge, and
/// following one would let a loop hang the command. Depth is capped for the same reason.
#[cfg(unix)]
fn loose_in_vault(vault: &std::path::Path) -> usize {
    use std::os::unix::fs::PermissionsExt;
    fn walk(dir: &std::path::Path, depth: u32, n: &mut usize) {
        if depth == 0 {
            return;
        }
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.permissions().mode() & 0o077 != 0 {
                *n += 1;
            }
            if meta.is_dir() {
                walk(&path, depth - 1, n);
            }
        }
    }
    let mut n = 0;
    // The root counts too. It is the user's own directory and D31 forbids narrowing it, but a
    // world-traversable root is exactly how the filenames below it leak, so staying silent about
    // it would report the containers and not the container.
    if std::fs::symlink_metadata(vault).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
        n += 1;
    }
    walk(vault, 6, &mut n);
    n
}

#[cfg(not(unix))]
fn loose_in_vault(_vault: &std::path::Path) -> usize {
    0
}

/// Every byte the board occupies, including the WAL sidecars. Unreadable files count as zero,
/// because a doctor that refuses to report a number it partly knows is less useful than one that
/// under-reports and keeps going.
fn board_bytes(path: &std::path::Path) -> u64 {
    let mut total = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    for side in db::sidecars(path) {
        total += std::fs::metadata(side).map(|m| m.len()).unwrap_or(0);
    }
    total
}

/// Read the world, then hand it to the pure functions above.
///
/// Every fallible read degrades to a `Warn` rather than aborting: a doctor that stops at the first
/// thing it cannot read is useless precisely when it is needed.
pub fn gather(now: f64, board: Option<&Path>) -> Report {
    let mut checks = Vec::new();
    let running = version::banner();
    // Set from the delivery hooks found below, and read by the per-lane freshness rows further
    // down — an event absent from this list means that lane's hook is not installed, which is
    // what `freshness_check` needs to tell "not firing" apart from "nothing to fire".
    //
    // **The event names, not the `bool` that used to stand here.** A board with `turn_end`
    // installed and `tool_post` missing has a working sweep and no mid-turn lane at all; one
    // shared flag reported that as both lanes healthy, which is the merge this change exists to
    // undo. The `bool` had exactly one reader and it is now this vector — leaving it beside its
    // replacement would have been the write-only field D23, D39 and D45 all record.
    let mut delivery_events: Vec<String> = Vec::new();

    // --- the binaries the hooks invoke -------------------------------------------------
    // **The host vendor, not Claude Code, and the constant that used to sit here made this the
    // fourth sighting of D91's shape.** `doctor` inspects a settings file to answer "are the
    // hooks installed and is their binary current"; naming Claude's file unconditionally meant a
    // Gemini session was told about a file it does not use, and a Gemini-only installation read
    // as *not installed*. Worse, the warning below quoted `~/.claude/settings.json` as a literal
    // while the read had gone elsewhere — an instrument naming a path it never opened.
    let vendor = crate::vendors::detect();
    let settings_file = hooks::settings_path(vendor);
    let named = match &settings_file {
        Ok(p) => p.display().to_string(),
        Err(_) => format!("~/{}/{}", vendor.config_dir, vendor.settings_file),
    };
    let settings = settings_file.and_then(|p| hooks::read_settings(&p));
    match &settings {
        Err(e) => checks.push(Check::new(
            "binary",
            Health::Warn,
            format!("could not read {named}: {e}"),
        )),
        Ok(v) => {
            let entries: Vec<HookBinary> = hooks::our_hook_exes(v)
                .into_iter()
                .map(|(event, exe)| {
                    let banner = std::process::Command::new(&exe)
                        .arg("--version")
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| {
                            String::from_utf8_lossy(&o.stdout)
                                .trim()
                                .trim_start_matches("amb ")
                                .to_string()
                        });
                    HookBinary { event, exe, banner }
                })
                .collect();
            delivery_events = entries.iter().map(|e| e.event.clone()).collect();
            checks.push(build_check(running, &entries));

            // Every scope the platform merges, not just this one: D77's duplicate spanned
            // `~/.claude/settings.json` and a project `.claude/settings.local.json`, so a check
            // reading one file could not have seen the defect it exists for.
            let home = std::env::var("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let cwd = std::env::current_dir().unwrap_or_default();
            let loaded: Vec<(String, Value)> = hooks::settings_sources(vendor, &home, &cwd)
                .into_iter()
                .filter_map(|(label, path)| hooks::read_settings(&path).ok().map(|v| (label, v)))
                .collect();
            checks.push(duplicate_check(&hooks::duplicate_hooks(&loaded)));
            // **`refuse` makes `amb` deliver nothing, on purpose, and a deliberate silence still
            // has to be reportable** (D149). This is the one command whose job is to name what
            // fails quietly, and a reader who forgot the setting — or inherited it from a repo or
            // a managed policy — would otherwise see an inbox that simply never arrives.
            checks.push(inbound_check(
                vendor
                    .inbound_setting
                    .map(|k| hooks::inbound_policy(k, &loaded))
                    .unwrap_or_default(),
            ));

            let (installed, missing) = hooks::memory_hooks(v, vendor);
            checks.push(if missing.is_empty() {
                Check::new(
                    "hooks",
                    Health::Ok,
                    format!("memory hooks installed on {}", installed.join(", ")),
                )
            } else {
                Check::new(
                    "hooks",
                    Health::Warn,
                    format!(
                        "memory hooks missing on {} — `amb install --memory` restores them. \
                         Omitting the flag now preserves whatever is installed; `--no-memory` is \
                         what removes them (D69)",
                        missing.join(", ")
                    ),
                )
            });
        }
    }

    // --- the engine underneath the board -----------------------------------------------
    checks.push(sqlite_check(crate::version::sqlite()));

    // --- the board ---------------------------------------------------------------------
    // One connection for every question the board answers — schema and integrity here, the
    // freshness lanes in the memory block below. An earlier form opened a second one for
    // freshness, which paid the whole open (and `migrate`'s version pass) twice per run.
    // **Injected, so a unit test never touches the real board** (D141). `gather` reaching
    // `db::db_path()` directly is the one place the impure shell was exercised against the live
    // environment: a `#[test]` calling `gather` opened — and, on a schema bump, *migrated* — the
    // machine-wide board, which is the mechanism behind the 2026-09-07 outage. `None` keeps the
    // production behaviour; a test passes a temporary path.
    let board_path = match board {
        Some(p) => Ok(p.to_path_buf()),
        None => db::db_path(),
    };
    let mut conn = None;
    match &board_path {
        Err(e) => checks.push(Check::new("board", Health::Warn, e.to_string())),
        Ok(path) => {
            checks.push(location_check(path));
            let exists = path.exists();
            // **Read the version even when the open is refused** (D141). A board *newer* than this
            // binary makes `open_at` return `SchemaVersion` rather than a connection, and that
            // error already carries the on-disk version. Discarding it via `.ok()` left `on_disk`
            // at `None`, which `schema_check` renders as "no board yet" — beside a non-zero `size`
            // row two lines down, the impossible pair that shipped during the 2026-09-07 lockout.
            // The error's `found` is the honest version, and it makes the `Bad` "newer amb" arm —
            // mutation-hardened but until now unreachable through this caller — actually fire.
            let mut on_disk = None;
            if exists {
                match db::open_at(path) {
                    Ok(c) => {
                        on_disk = c
                            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                            .ok();
                        conn = Some(c);
                    }
                    Err(crate::Error::SchemaVersion { found, .. }) => on_disk = Some(found),
                    Err(_) => {}
                }
            }
            checks.push(schema_check(on_disk, db::SCHEMA_VERSION, exists));
            if exists {
                checks.push(integrity_check(Integrity::from_probe(
                    conn.as_ref().map(db::quick_check),
                )));
                checks.push(size_check(board_bytes(path)));
            }
        }
    }
    // --- and whether the delivery lane is actually firing -------------------------------
    // **The core lane had no freshness row while both memory lanes did.** `build_check` answers
    // "is a hook installed and is its binary current"; that is three of the four conditions the
    // `freshness_check` docstring names, and the fourth — does an event ever *arrive* — was asked
    // only of memory. Mail is what this tool is for, so the lane most worth watching was the one
    // nothing watched.
    //
    // `reads.delivered_at` is the ledger: `mark_delivered_all` stamps it per recipient when mail
    // is put in front of a session, so `max()` is the last moment delivery demonstrably worked.
    //
    // **"No schema change and no new counter" stood here and was the defect.** It was true and
    // well-argued when written — D89's lesson is that an instrument invented for a question tends
    // to answer a different one, so reusing the record the delivery path already keeps was the
    // conservative choice. Then D143 split that path in two and the ledger did not follow. One
    // `max()` over both lanes meant the mid-turn lane could die outright without moving the
    // number: since D143 shipped, 3 of 47 messages were urgent, so ~94% of what this row watched
    // could only ever have come from the sweep. A comment that argues for the design you have is
    // the hardest kind to disbelieve, and this one outlived the design it was arguing for.
    //
    // The `installed` argument is `installed || last.is_some()` per lane, and the disjunction is
    // the point. Hooks are one way mail is delivered; `amb watch` under a Monitor tool is another
    // (D9's `monitor` mode), and it stamps the same column through the same function. Passing the
    // hook state alone made the row answer "not installed, so nothing can arrive" over a board
    // where delivery had demonstrably just happened — a sentence contradicted by the very
    // timestamp the row was reading. An instrument that reports a mechanism as impossible while
    // holding its output is this project's own catalogued failure, and this one was caught by the
    // e2e test rather than by the argument, which is the order that keeps happening.
    //
    // **This comment named `amb inbox` as that second writer until schema 18, and it never was
    // one.** `inbox` takes `&Connection`; stamping requires `&mut`, so the claim was refutable
    // from the signature. The substance held — a non-hook path does stamp the column — which is
    // exactly why nobody checked which one.
    if let Some(c) = conn.as_ref() {
        // Rows written before schema 18 carry no lane and belong to neither. Counting them is
        // what lets a freshly migrated board say "nothing attributed yet" instead of raising two
        // warnings about lanes that have been working all along.
        let pre_ledger: i64 = c
            .query_row(
                "SELECT count(*) FROM reads WHERE delivered_at IS NOT NULL AND lane IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        // The population behind the mid-turn row. Without it, "nobody sent urgent mail" and "the
        // urgent lane is dead" print the same sentence — the D89 failure this change repairs,
        // reappearing one level up if the number is published without its denominator (D148).
        let urgent_sent: i64 = c
            .query_row("SELECT count(*) FROM messages WHERE urgent = 1", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);
        for lane in crate::messages::Lane::ALL {
            let last: Option<f64> = c
                .query_row(
                    "SELECT max(delivered_at) FROM reads WHERE lane = ?1",
                    [lane.as_str()],
                    |r| r.get(0),
                )
                .ok()
                .flatten();
            // Per lane, against the vendor's own event names (D111). A board with `turn_end`
            // installed and `tool_post` missing has a working sweep and no mid-turn lane at all;
            // the single flag that used to be passed here called that both lanes healthy.
            let installed = match lane {
                crate::messages::Lane::Sweep => delivery_events
                    .iter()
                    .any(|e| e == vendor.events.session_start || e == vendor.events.turn_end),
                crate::messages::Lane::Urgent => {
                    delivery_events.iter().any(|e| e == vendor.events.tool_post)
                }
            };
            checks.push(lane_check(
                lane,
                last,
                now,
                installed || last.is_some(),
                pre_ledger,
                urgent_sent,
            ));
        }
    }

    checks.push(vendors_check(
        crate::vendors::problems(),
        crate::vendors::all().len(),
    ));

    // --- the memory layer, and whether its lanes are actually firing --------------------
    match crate::memory::vault_path() {
        None => checks.push(Check::new(
            "vault",
            Health::Ok,
            "AMB_VAULT unset — memory is off, which is the default (D35)",
        )),
        Some(v) => {
            checks.push(vault_check(
                &v,
                v.is_dir().then(|| crate::memory::count_on_disk(&v)),
                if v.is_dir() { loose_in_vault(&v) } else { 0 },
            ));
            let memory_on = settings
                .as_ref()
                .ok()
                .map(|s| hooks::memory_hooks(s, vendor).1.is_empty())
                .unwrap_or(false);
            if let Some(conn) = conn.as_ref() {
                for (name, event) in [
                    ("inject:session", "injected"),
                    ("inject:file", "injected_file"),
                ] {
                    let last: Option<f64> = conn
                        .query_row(
                            "SELECT max(ts) FROM note_events WHERE event = ?1",
                            [event],
                            |r| r.get(0),
                        )
                        .ok()
                        .flatten();
                    checks.push(freshness_check(name, last, now, memory_on));
                }
            }
        }
    }

    Report { checks }
}

#[cfg(test)]
mod tests {

    /// **A refused manifest must be visible, and a healthy one must not nag.** The loader
    /// collects problems rather than raising them (D9 forbids failing on the hook path), so this
    /// check is the only thing that ever says a file was ignored — and both rows matter, because
    /// a warning that fires on every run is one nobody reads by the third time.
    #[test]
    fn a_refused_vendor_manifest_is_reported_and_a_clean_load_is_quiet() {
        let clean = vendors_check(&[], crate::vendors::VENDORS.len());
        assert_eq!(clean.health, Health::Ok);
        assert!(
            !clean.detail.contains("~/.config"),
            "with nothing added, the path is noise: {}",
            clean.detail
        );

        let added = vendors_check(&[], crate::vendors::VENDORS.len() + 2);
        assert!(
            added.detail.contains("2 from ~/.config/amb/vendors"),
            "a user-added vendor is worth naming: {}",
            added.detail
        );

        let broken = vendors_check(
            &[crate::vendors::Problem {
                file: "copilot.json".into(),
                detail: "missing or empty \"config_dir\"".into(),
            }],
            crate::vendors::VENDORS.len(),
        );
        assert_eq!(broken.health, Health::Warn);
        assert!(broken.detail.contains("copilot.json"), "{}", broken.detail);
        assert!(
            broken.detail.contains("config_dir"),
            "the reason travels with the file name, or the person cannot fix it: {}",
            broken.detail
        );
    }
    use super::*;

    /// Every probe shape lands on the verdict its Check will name — all four rows, because the
    /// map from what [`gather`] saw to what doctor prints used to live inline there, tested by
    /// nothing (the `Some(Err(_))` arm in particular was exercised by no test at all).
    #[test]
    fn every_probe_shape_names_its_verdict() {
        assert!(matches!(
            Integrity::from_probe(None),
            Integrity::CouldNotRun
        ));
        assert!(matches!(
            Integrity::from_probe(Some(Err(crate::error::Error::NoSuchMessage(0)))),
            Integrity::CouldNotRun
        ));
        assert!(matches!(
            Integrity::from_probe(Some(Ok(None))),
            Integrity::Passed
        ));
        assert!(matches!(
            Integrity::from_probe(Some(Ok(Some("page 2".into())))),
            Integrity::Failed(ref e) if e == "page 2"
        ));
    }

    /// **A truth table, because the guard is a comparison and comparisons relax silently.**
    ///
    /// M27 found thirty-seven of forty survivors in one renderer sitting on the `if` that decides
    /// whether a line renders at all, ten of them the literal edit `x > 0` -> `x >= 0`. A
    /// presence-only test cannot see that relaxation. A row on each side of the boundary fails in
    /// both directions, and the `at` row is the one that pins which operator this is.
    #[test]
    fn the_size_row_fires_at_the_threshold_and_not_before() {
        let at = db::PRUNE_AT_BYTES;
        for (bytes, expected, why) in [
            (0u64, Health::Ok, "an empty board"),
            (at - 1, Health::Ok, "one byte below the threshold"),
            (at, Health::Warn, "exactly the number D83 names"),
            (at * 2, Health::Warn, "well past it"),
        ] {
            assert_eq!(size_check(bytes).health, expected, "{why}");
        }
    }

    /// **The row must state both numbers, or D83 is still unreadable.**
    ///
    /// D95's rule is that a stated threshold needs something able to say whether it is *reachable*,
    /// not merely something that reports a size. A row printing `0.5 MB` alone would leave the
    /// reader to go and look 50 MB up, which is the work this row exists to remove.
    #[test]
    fn the_size_row_names_the_threshold_as_well_as_the_size() {
        let d = size_check(0).detail;
        assert!(d.contains("50 MB"), "the threshold is missing: {d}");
        assert!(d.contains("0.0 MB"), "the current size is missing: {d}");
        assert!(d.contains("D83"), "nothing points at the decision: {d}");
    }

    /// All three integrity verdicts, as a truth table — one presence row per health (M27).
    ///
    /// The `Bad` arm must carry the *response*, not just the diagnosis: the one useful fact
    /// about a corrupt board is that deleting it loses nothing (D15/D34), and a corruption
    /// message without it reads as data loss to exactly the person it lands on.
    #[test]
    fn every_integrity_verdict_says_what_it_means() {
        let unknowable = integrity_check(Integrity::CouldNotRun);
        assert_eq!(unknowable.health, Health::Warn);

        let healthy = integrity_check(Integrity::Passed);
        assert_eq!(healthy.health, Health::Ok);

        let hurt = integrity_check(Integrity::Failed("row 12 missing from index".into()));
        assert_eq!(hurt.health, Health::Bad);
        assert!(hurt.detail.contains("row 12"), "{}", hurt.detail);
        assert!(
            hurt.detail.contains("no note is lost"),
            "corruption without the response reads as data loss: {}",
            hurt.detail
        );
        for c in [unknowable, healthy, hurt] {
            crate::assert_rendered_shape("integrity_check", &c.detail);
        }
    }

    /// The vault line was an unconditional `Ok`; both directions now assert.
    ///
    /// A quick check on the real defect: `AMB_VAULT` pointing at nothing must be `Bad` and say
    /// what fails, and a healthy vault must carry its note count — the number that makes drift
    /// against the index askable at all.
    #[test]
    fn the_vault_line_is_a_verdict_rather_than_an_echo() {
        let gone = vault_check(std::path::Path::new("/v/typo"), None, 0);
        assert_eq!(gone.health, Health::Bad);
        assert!(gone.detail.contains("observe will fail"), "{}", gone.detail);

        let there = vault_check(std::path::Path::new("/v/real"), Some(21), 0);
        assert_eq!(there.health, Health::Ok);
        assert!(there.detail.contains("21 note(s)"), "{}", there.detail);
        for c in [gone, there] {
            crate::assert_rendered_shape("vault_check", &c.detail);
        }
    }

    /// A truth table over the count guard, because `loose > 0` is the spelling M27 measured as
    /// this project's commonest survivor: thirty-seven of `status.rs`'s forty mutants sat on an
    /// `if` deciding whether a line renders, ten of them the literal `x > 0` -> `x >= 0`.
    ///
    /// The `0` row is what kills that relaxation — under `>=` a clean vault would raise the alarm,
    /// and a presence-only test asserting "a loose vault warns" passes either way. The `1` row is
    /// the presence assertion that keeps the `0` row from being vacuous (M27's absence-only trap:
    /// asserting a line is missing proves nothing unless the renderer got that far).
    #[test]
    fn only_a_loose_vault_raises_the_alarm_and_it_says_what_leaks() {
        let p = std::path::Path::new("/v/real");
        let clean = vault_check(p, Some(21), 0);
        assert_eq!(clean.health, Health::Ok, "{}", clean.detail);
        assert!(
            !clean.detail.contains("readable by other users"),
            "a private vault raises nothing: {}",
            clean.detail
        );
        assert!(
            clean.detail.contains("owner-only"),
            "and says so positively, so the absence above has a proven premise: {}",
            clean.detail
        );

        for n in [1usize, 11] {
            let loose = vault_check(p, Some(21), n);
            assert_eq!(loose.health, Health::Warn, "{}", loose.detail);
            assert!(
                loose.detail.contains(&format!("{n} of them")),
                "the count reaches the page rather than a bare adjective: {}",
                loose.detail
            );
            // The *consequence*, not just the fact. A 0755 directory over 0600 notes still leaks
            // titles, and a reader who knows the notes are 0600 would otherwise dismiss this.
            assert!(
                loose.detail.contains("filename is its title"),
                "it says what actually leaks: {}",
                loose.detail
            );
            assert!(
                loose.detail.contains("chmod -R go-rwx"),
                "and the exact command, as the stale-binary row does (D73): {}",
                loose.detail
            );
            crate::assert_rendered_shape("vault_check loose", &loose.detail);
        }
    }

    /// The size the row prints is the size the board is, at a value where being wrong shows.
    ///
    /// **Two tests covered half of this each and the halves did not overlap** (M42). All four
    /// arithmetic mutants on `let mb = bytes as f64 / (1024.0 * 1024.0)` survived the whole suite.
    /// The test above *does* assert the rendered size — at `size_check(0)`, and **zero is the
    /// fixed point of every one of them**: `0/x`, `0*x` and `0%x` all render `0.0`. Its sibling
    /// uses `at - 1`, `at` and `at * 2`, which do discriminate, and asserts only `.health`.
    ///
    /// Neither test is wrong and neither name oversells what it does. This is M17's fixture
    /// problem arriving through a *pair* of tests rather than one: the input that reaches the
    /// branch and the assertion that inspects it were in different functions.
    ///
    /// `limit` on the next line is identical arithmetic and its mutants were **caught**, because
    /// it is computed from a constant and the test above asserts `"50 MB"` appears. Same
    /// expression, same file, one guarded and one not, decided entirely by which operand the
    /// fixture made interesting.
    #[test]
    fn the_size_row_prints_the_size_and_not_merely_a_number() {
        let mb = 1024 * 1024;
        for (bytes, expected, why) in [
            // Kept deliberately, and it proves nothing about the arithmetic — every mutation of
            // that line agrees at zero. Deleting it would lose the empty-board case the rest of
            // this table does not cover; leaving it unlabelled is how it came to stand in for
            // coverage it never had.
            (0, "0.0 MB", "an empty board — degenerate, see above"),
            (3 * mb, "3.0 MB", "a plain size below the threshold"),
            (
                db::PRUNE_AT_BYTES,
                "50.0 MB",
                "exactly the threshold, on the Warn branch",
            ),
        ] {
            let d = size_check(bytes).detail;
            assert!(d.contains(expected), "{why}: expected {expected} in {d}");
        }
    }

    /// **The sidecars are part of the board, and a fixture with only a main file cannot see it.**
    ///
    /// In WAL mode the `-wal` file holds committed transactions the main file does not yet contain,
    /// so summing one file understates a busy board. The second half of this test is the fixture
    /// that reaches the branch — M17's rule, applied before rather than after: without those two
    /// `write`s the loop over the suffixes could be deleted and the first assertion would still
    /// pass.
    #[test]
    fn the_board_size_includes_the_wal_sidecars() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("board.db");
        std::fs::write(&db, vec![0u8; 100]).expect("main");
        assert_eq!(board_bytes(&db), 100, "the main file alone");

        std::fs::write(dir.path().join("board.db-wal"), vec![0u8; 250]).expect("wal");
        std::fs::write(dir.path().join("board.db-shm"), vec![0u8; 30]).expect("shm");
        assert_eq!(
            board_bytes(&db),
            380,
            "a WAL board's committed bytes were not counted"
        );
    }

    /// A board that is not there is zero bytes, not a panic — `gather` reports every failure it
    /// can survive rather than aborting on the first.
    #[test]
    fn a_missing_board_is_zero_rather_than_an_error() {
        assert_eq!(board_bytes(std::path::Path::new("/no/such/board.db")), 0);
    }

    /// The three levels reach a reader as three distinct markers.
    ///
    /// **Found by mutation: `glyph` could return `""` for all three and nothing went red.** It is
    /// the column a human scans, and D69's whole argument is that "I could not tell" must not be
    /// rendered as either good news or bad — a rule that only holds if the renderings differ.
    /// Asserted as a set rather than as three literals, so the wording stays free to change while
    /// the distinction cannot collapse.
    #[test]
    fn each_health_level_is_a_distinct_marker() {
        let all = [Health::Ok, Health::Warn, Health::Bad];
        let glyphs: Vec<&str> = all.iter().map(|h| h.glyph()).collect();
        let names: Vec<&str> = all.iter().map(|h| h.as_str()).collect();
        for set in [&glyphs, &names] {
            for (i, a) in set.iter().enumerate() {
                assert!(!a.trim().is_empty(), "a level rendered as nothing: {set:?}");
                for b in &set[i + 1..] {
                    assert_ne!(a, b, "two levels render identically: {set:?}");
                }
            }
        }
        // The one literal worth pinning: a reader greps for it, and lowercasing it to match the
        // others would be a readability change that quietly removes the alarm.
        assert_eq!(Health::Bad.glyph().trim(), "BAD");
    }

    /// `worst` is the verdict a script reads — the process always exits 0 (D73) — and the JSON
    /// surface carries every check.
    ///
    /// **Found by mutation: `Report::to_json` could return `Default::default()` — an empty
    /// value — and nothing went red.** Five keys, none asserted anywhere. `doctor --json` is what
    /// a script reads to decide whether this machine is healthy, so an empty document is a
    /// health check that answers every question with silence.
    ///
    /// `worst` is asserted through all three levels because it is the one field automation can
    /// read — `amb doctor` always exits 0 (D73): reporting
    /// `Bad` as `Ok` is the failure that matters, and it needs the precedence to be wrong in only
    /// one direction to happen.
    #[test]
    fn the_report_surfaces_every_check_and_the_worst_of_them() {
        let report = |levels: &[Health]| Report {
            checks: levels
                .iter()
                .enumerate()
                .map(|(i, h)| Check::new("binary", *h, format!("detail {i}")))
                .collect(),
        };

        assert_eq!(report(&[Health::Ok, Health::Ok]).worst(), Health::Ok);
        assert_eq!(report(&[Health::Ok, Health::Warn]).worst(), Health::Warn);
        assert_eq!(
            report(&[Health::Warn, Health::Bad]).worst(),
            Health::Bad,
            "one broken thing outranks any number of warnings"
        );

        let doc = report(&[Health::Ok, Health::Bad]).to_json();
        assert_eq!(doc["worst"], Health::Bad.as_str());
        let checks = doc["checks"].as_array().expect("checks is an array");
        assert_eq!(checks.len(), 2, "every check reaches the machine surface");
        assert_eq!(checks[0]["name"], "binary");
        assert_eq!(checks[0]["health"], Health::Ok.as_str());
        assert_eq!(checks[1]["health"], Health::Bad.as_str());
        assert_eq!(checks[1]["detail"], "detail 1");
    }

    /// Schema drift is only `Bad` in the direction that breaks every hook on the machine.
    ///
    /// **Found by mutation: five survivors on one guard.** Three of the four arms report `Ok`, so
    /// `health` alone cannot tell them apart — the *detail* is the whole answer, and nothing
    /// asserted it. That matters because this is the check for the condition that has recurred
    /// five times (D73, D94): a board written by a newer `amb` than the binary the hooks invoke.
    /// Reporting "board and binary agree at 11" while they do not is the precise failure.
    #[test]
    fn schema_drift_is_reported_in_the_one_direction_that_breaks_hooks() {
        let bad = schema_check(Some(13), 12, true);
        assert_eq!(bad.health, Health::Bad);
        assert!(bad.detail.contains("newer amb"), "{}", bad.detail);

        // Older is ordinary: the next open migrates it. Ok, but it must say so rather than claim
        // agreement — flipping `<` to `<=` or to `==` swaps these two messages silently.
        let older = schema_check(Some(11), 12, true);
        assert_eq!(older.health, Health::Ok);
        assert!(
            older.detail.contains("migrates it to 12"),
            "{}",
            older.detail
        );

        let agreed = schema_check(Some(12), 12, true);
        assert_eq!(agreed.health, Health::Ok);
        assert!(agreed.detail.contains("agree at 12"), "{}", agreed.detail);

        // The two faces of `None`, which used to be one (D141). Absent is "no board yet"; present
        // but unopenable is a `Warn`, never "no board yet" — the `exists` flag is what keeps the
        // schema line from denying a board a `size` row is measuring. Both rows here, so this is a
        // truth table rather than an absence-only assertion (M27): the presence row fails if the
        // `Warn` arm stops rendering, the absence row if "no board yet" leaks into the present case.
        let absent = schema_check(None, 12, false);
        assert_eq!(absent.health, Health::Ok);
        assert!(absent.detail.contains("no board yet"), "{}", absent.detail);

        let unreadable = schema_check(None, 12, true);
        assert_eq!(unreadable.health, Health::Warn);
        assert!(
            unreadable.detail.contains("exists but") && !unreadable.detail.contains("no board yet"),
            "a present board must not read as absent: {}",
            unreadable.detail
        );
    }

    /// `duplicate_check`'s verdict, both directions.
    ///
    /// **Written because mutating it to `if true` — always Ok — survived every other test here.**
    /// `duplicate_hooks` has a full truth table, but that covers the *detector*; nothing covered
    /// the *decision*, so a check that had stopped escalating would have reported a healthy
    /// machine while D77's defect ran. M27's shape: presence-only coverage cannot see a guard that
    /// silently stopped firing.
    #[test]
    fn duplicate_hooks_escalate_and_an_empty_list_does_not() {
        let ok = duplicate_check(&[]);
        assert_eq!(ok.health, Health::Ok);
        assert!(ok.detail.contains("no amb hook"), "{}", ok.detail);

        let bad = duplicate_check(&[hooks::DuplicateHook {
            event: "SessionStart".into(),
            command: "/bin/amb hook memory".into(),
            sources: vec!["user".into(), "project local".into()],
        }]);
        assert_eq!(
            bad.health,
            Health::Bad,
            "a duplicate corrupts D59's ratio silently; it is not a warning"
        );
        // The reader has to know which files to edit, so both scopes must be named.
        assert!(bad.detail.contains("user"), "{}", bad.detail);
        assert!(bad.detail.contains("project local"), "{}", bad.detail);
        assert!(bad.detail.contains("SessionStart"), "{}", bad.detail);
        assert!(
            bad.detail.contains("2x"),
            "the multiplier is the point: {}",
            bad.detail
        );
    }

    /// A truth table across the 3.51.3 boundary, not a list of needles.
    ///
    /// **Every row is a presence row, deliberately.** M27 records that an absence-only assertion
    /// carries an unproven premise — it passes when the enclosing block never rendered. Each row
    /// here asserts a health *and* a phrase, so a `sqlite_check` that stopped producing a check at
    /// all fails rather than passing vacuously.
    ///
    /// The two rows either side of the boundary are the point: `>=` relaxed to `>` flips 3.51.3
    /// itself from Ok to Bad, and `<` relaxed to `<=` flips it the other way.
    #[test]
    fn the_sqlite_floor_is_the_wal_reset_fix_and_the_boundary_is_pinned() {
        for (version, want, phrase) in [
            // Fourteen years of affected releases, and the one this board would have shipped on.
            ("3.7.0", Health::Bad, "predates the WAL-reset fix"),
            ("3.51.2", Health::Bad, "predates the WAL-reset fix"),
            // The fix itself. Ok, and this row is what an off-by-one reddens.
            ("3.51.3", Health::Ok, "past the 3.51.3 WAL-reset fix"),
            ("3.53.2", Health::Ok, "past the 3.51.3 WAL-reset fix"),
            ("4.0.0", Health::Ok, "past the 3.51.3 WAL-reset fix"),
            // Minor and patch must not be compared lexically: "3.9.0" > "3.51.3" as strings.
            ("3.9.0", Health::Bad, "predates the WAL-reset fix"),
            // A shape it cannot judge is a warning, never a silent pass.
            ("not-a-version", Health::Warn, "not major.minor.patch"),
            ("3.51", Health::Warn, "not major.minor.patch"),
        ] {
            let c = sqlite_check(version);
            assert_eq!(c.health, want, "{version} judged wrong: {}", c.detail);
            assert!(
                c.detail.contains(phrase),
                "{version} did not say {phrase:?}: {}",
                c.detail
            );
        }
    }

    /// The engine is reported at all, from the real build.
    ///
    /// `gather` assembling a report that silently omits the row is the failure this guards, and it
    /// is the half the truth table above cannot see — that table proves `sqlite_check` is correct,
    /// not that anybody calls it.
    #[test]
    fn the_report_names_the_storage_engine() {
        // A path that does not exist, so `gather` never opens — let alone migrates — the real
        // board (D141). The `sqlite` row is board-independent, so an absent board proves the
        // point without a side effect. Before injection this called the real `db_path()` and was
        // the in-process test that migrated the shared board on a schema bump.
        let report = gather(
            1_700_000_000.0,
            Some(Path::new("/nonexistent/amb/doctor-test.db")),
        );
        let found = report.checks.iter().find(|c| c.name == "sqlite");
        let found = found.expect("doctor must report the bundled sqlite build");
        assert!(
            found.detail.contains(crate::version::sqlite()),
            "the row does not carry the version actually compiled in: {}",
            found.detail
        );
    }

    /// A board newer than the binary is reported as the stale-binary fault, never as absent (D141).
    ///
    /// Two assertions, and the second is studygo's **conservation-invariant** framing rather than
    /// mine. The first pins the H1 fix: the newer-board `Bad` arm is now reachable *through
    /// `gather`*, where before it was unreachable because the refused open discarded the version
    /// and `schema_check(None, …)` said "no board yet". The second is mechanism-independent — a
    /// report is wrong on its face if it calls the board absent while another row measures its
    /// bytes, whatever caused it — so it keeps holding if a future refactor moves where the
    /// version is read. It is red against exactly the report that shipped on 2026-09-07.
    #[test]
    fn a_newer_board_is_reported_stale_and_never_as_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("board.db");
        // Create it at the current schema, then stamp it one past — what a newer binary's
        // migration leaves behind, and what makes `open_at` refuse this build.
        {
            let conn = db::open_at(&path).expect("create board");
            let v: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .expect("read version");
            conn.execute_batch(&format!("PRAGMA user_version = {}", v + 1))
                .expect("stamp forward");
        }

        let report = gather(1_700_000_000.0, Some(&path));
        let schema = report
            .checks
            .iter()
            .find(|c| c.name == "schema")
            .expect("a schema row");
        assert_eq!(
            schema.health,
            Health::Bad,
            "a newer board is the stale-binary fault, not health: {}",
            schema.detail
        );
        assert!(
            schema.detail.contains("newer amb"),
            "the schema row must name the fault, not deny the board exists: {}",
            schema.detail
        );

        // The conservation invariant: "no board yet" and a measured size cannot both appear. It
        // holds over *any* report `gather` produces, and is what fired on the day the two shipped
        // together. Here `absent` is false and a size row is present, so the report is coherent —
        // and the same assertion goes red if H1 regresses and the schema row reverts to absent.
        let absent = report
            .checks
            .iter()
            .any(|c| c.name == "schema" && c.detail.contains("no board yet"));
        let sized = report.checks.iter().any(|c| c.name == "size");
        assert!(
            !(absent && sized),
            "the report calls the board absent while a size row measures it (the 2026-09-07 pairing)"
        );
        assert!(
            sized,
            "an existing board must render a size row, or the invariant is vacuous"
        );
    }

    /// A board present but unopenable is reported present, never absent (D141) — the `Err(_)` path
    /// the test above never reaches.
    ///
    /// **This is the residual a review found one arm below the H1 fix.** That fix special-cased the
    /// *newer-board* error and left every other failed open — a corrupt or locked board, or the
    /// `DirtyMigration` refusal D141 itself introduced — in the arm that discards the version, so
    /// `schema_check(None, …)` said "no board yet" beside a `size` row measuring the same file. The
    /// conservation invariant held in the test above and was violated in production, because the
    /// test drove only the one mechanism it was written for. A corrupt board exercises the general
    /// path, so the invariant is now checked mechanism-independently rather than for one error.
    #[test]
    fn a_present_but_unopenable_board_is_never_reported_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("board.db");
        std::fs::write(&path, b"this is not a sqlite database").expect("clobber");

        let report = gather(1_700_000_000.0, Some(&path));
        let schema = report
            .checks
            .iter()
            .find(|c| c.name == "schema")
            .expect("schema row");
        assert!(
            !schema.detail.contains("no board yet"),
            "a corrupt board that exists must not read as absent: {}",
            schema.detail
        );
        // The conservation invariant, on the non-schema failure path this time.
        let absent = report
            .checks
            .iter()
            .any(|c| c.name == "schema" && c.detail.contains("no board yet"));
        let sized = report.checks.iter().any(|c| c.name == "size");
        assert!(
            !(absent && sized),
            "the report calls the board absent while a size row measures it"
        );
        assert!(
            sized,
            "an existing board must render a size row, or the invariant is vacuous"
        );
    }

    /// Freshness reads in the coarsest useful unit, and never cries about ordinary silence.
    ///
    /// **Found by mutation: five survivors across three comparisons.** Each is a boundary — the
    /// minute/hour cut, the hour/day cut, and the week at which a quiet lane becomes worth
    /// mentioning — and every one was asserted at no point on either side of itself.
    ///
    /// The last is the one with teeth: `>` becoming `>=` is invisible except at exactly a week,
    /// and this check is *deliberately never `Bad`* because a doctor that alarms on ordinary
    /// silence is a doctor nobody runs.
    #[test]
    fn freshness_reads_in_the_coarsest_unit_and_warns_only_after_a_week() {
        let at = |hours: f64| freshness_check("inject:session", Some(0.0), hours * 3600.0, true);

        assert!(
            at(0.5).detail.contains("30 minute(s) ago"),
            "{}",
            at(0.5).detail
        );
        assert!(
            at(1.0).detail.contains("1.0 hour(s) ago"),
            "{}",
            at(1.0).detail
        );
        assert!(
            at(10.0).detail.contains("10.0 hour(s) ago"),
            "{}",
            at(10.0).detail
        );
        assert!(
            at(48.0).detail.contains("2.0 day(s) ago"),
            "{}",
            at(48.0).detail
        );

        assert_eq!(
            at(168.0).health,
            Health::Ok,
            "a week exactly is still quiet, not stale"
        );
        assert_eq!(at(169.0).health, Health::Warn);
        assert_ne!(
            at(1000.0).health,
            Health::Bad,
            "a quiet lane is never an emergency"
        );

        // The two non-numeric answers, which are warnings that name their own ambiguity rather
        // than findings.
        let never = freshness_check("inject:file", None, 0.0, true);
        assert_eq!(never.health, Health::Warn);
        assert!(never.detail.contains("not firing"), "{}", never.detail);
        let off = freshness_check("inject:file", None, 0.0, false);
        assert_eq!(off.health, Health::Warn);
        assert!(off.detail.contains("not installed"), "{}", off.detail);
    }

    fn hook(event: &str, exe: &str, banner: Option<&str>) -> HookBinary {
        HookBinary {
            event: event.to_string(),
            exe: exe.to_string(),
            banner: banner.map(str::to_string),
        }
    }

    /// Two paths are not a problem; two *builds* are. This is the four-occurrence failure.
    #[test]
    fn a_hook_running_a_different_build_is_the_finding_not_a_different_path() {
        let here = "0.1.0 (abc1234 2026-08-28, schema 8)";
        let copy = hook("Stop", "/Users/x/.local/bin/amb", Some(here));
        assert_eq!(
            build_check(here, &[copy]).health,
            Health::Ok,
            "a copy of the same build at another path is the intended arrangement"
        );

        let stale = hook(
            "Stop",
            "/Users/x/.local/bin/amb",
            Some("0.1.0 (999aaaa 2026-08-01, schema 4)"),
        );
        let c = build_check(here, &[stale]);
        assert_eq!(c.health, Health::Bad);
        assert!(c.detail.contains("schema 4"), "names what the hook runs");
        assert!(c.detail.contains("cp "), "says how to fix it");
    }

    /// A hook pointing at something that will not start is worse than one pointing at an old
    /// build, and must not be reported as merely stale.
    #[test]
    fn a_hook_binary_that_cannot_run_outranks_a_stale_one() {
        let here = "0.1.0 (abc1234 2026-08-28, schema 8)";
        let c = build_check(here, &[hook("Stop", "/gone/amb", None)]);
        assert_eq!(c.health, Health::Bad);
        assert!(c.detail.contains("could not be run"));
    }

    #[test]
    fn no_hooks_at_all_is_a_warning_not_a_pass() {
        let c = build_check("x", &[]);
        assert_eq!(c.health, Health::Warn);
        assert!(c.detail.contains("amb install"));
    }

    /// A board newer than the binary is the stale-binary failure from the other side.
    #[test]
    fn a_board_newer_than_the_binary_is_bad_and_older_is_routine() {
        assert_eq!(schema_check(Some(9), 8, true).health, Health::Bad);
        assert_eq!(schema_check(Some(7), 8, true).health, Health::Ok);
        assert_eq!(schema_check(Some(8), 8, true).health, Health::Ok);
        assert_eq!(schema_check(None, 8, false).health, Health::Ok);
    }

    /// Installed is three of four conditions; this is the fourth.
    #[test]
    fn an_installed_lane_that_has_never_fired_is_distinguished_from_one_that_is_off() {
        let now = 1_000_000.0;
        assert_eq!(
            freshness_check("x", None, now, false).health,
            Health::Warn,
            "not installed"
        );
        let never = freshness_check("x", None, now, true);
        assert_eq!(never.health, Health::Warn);
        assert!(
            never.detail.contains("not firing"),
            "installed-but-silent must say so; that is D69's failure"
        );
        assert_eq!(
            freshness_check("x", Some(now - 60.0), now, true).health,
            Health::Ok
        );
    }

    /// Quiet is normal for the path lane, so age alone never escalates past a warning.
    #[test]
    fn an_old_event_warns_and_never_reports_bad() {
        let now = 1_000_000.0;
        let old = freshness_check("x", Some(now - 3600.0 * 24.0 * 30.0), now, true);
        assert_eq!(old.health, Health::Warn);
        assert!(old.detail.contains("day(s) ago"));
    }

    /// The summary must take the worst answer, or a `BAD` line scrolls past under an `ok`.
    #[test]
    fn the_summary_takes_the_worst_check() {
        let r = |h: Health| Report {
            checks: vec![Check::new("a", Health::Ok, ""), Check::new("b", h, "")],
        };
        assert_eq!(r(Health::Ok).worst(), Health::Ok);
        assert_eq!(r(Health::Warn).worst(), Health::Warn);
        assert_eq!(r(Health::Bad).worst(), Health::Bad);
    }

    /// Every reason a delivery lane can be silent, as a truth table.
    ///
    /// **A truth table and not a needle list, for M27's reason**: most of these outcomes are
    /// about what a row does *not* say, and an absence-only assertion has an unproven premise —
    /// if `lane_check` stopped rendering at all, every "must not contain" would still pass. The
    /// two `last event` rows are the presence rows that prove the function got that far.
    ///
    /// The case that matters most is `Urgent` with nothing sent. Printing `freshness_check`'s
    /// "either it has not fired yet or it is not firing" there would be D91's zero by
    /// construction arriving *through the fix for D91* — a lane reported as suspect on a board
    /// that has never given it anything to carry. Its `Ok` is the assertion that stops it.
    ///
    /// Named fields rather than a tuple because clippy refused the 7-tuple, and it was right to:
    /// `(true, None, 0, 0)` is unreadable at the call site and two of those columns are `i64`
    /// counts that would silently swap.
    #[test]
    fn every_reason_a_delivery_lane_can_be_silent_prints_its_own_sentence() {
        use crate::messages::Lane;
        struct Case {
            lane: Lane,
            installed: bool,
            last: Option<f64>,
            pre_ledger: i64,
            urgent_sent: i64,
            health: Health,
            needle: &'static str,
        }
        let now = 1_000_000.0;
        let case = |lane, installed, last, pre_ledger, urgent_sent, health, needle| Case {
            lane,
            installed,
            last,
            pre_ledger,
            urgent_sent,
            health,
            needle,
        };
        let fresh = Some(now - 60.0);
        let cases = [
            // Neither lane's hook is installed: nothing can arrive, and that is not a silence.
            case(
                Lane::Sweep,
                false,
                None,
                0,
                0,
                Health::Warn,
                "not installed",
            ),
            case(
                Lane::Urgent,
                false,
                None,
                0,
                3,
                Health::Warn,
                "not installed",
            ),
            // The presence rows. Without these, every assertion below is vacuous.
            case(Lane::Sweep, true, fresh, 0, 0, Health::Ok, "last event"),
            case(Lane::Urgent, true, fresh, 0, 3, Health::Ok, "last event"),
            // Installed and never fired, on a lane that is always eligible. Genuinely suspect.
            case(
                Lane::Sweep,
                true,
                None,
                0,
                0,
                Health::Warn,
                "no event has ever been recorded",
            ),
            // A freshly migrated board: deliveries exist but predate the ledger. Not an alarm.
            case(
                Lane::Sweep,
                true,
                None,
                7,
                0,
                Health::Ok,
                "predate the lane ledger",
            ),
            case(
                Lane::Urgent,
                true,
                None,
                7,
                3,
                Health::Ok,
                "predate the lane ledger",
            ),
            // Nobody has ever sent urgent mail. The lane cannot have fired, and saying it might
            // be broken would be the exact reading this change exists to remove.
            case(
                Lane::Urgent,
                true,
                None,
                0,
                0,
                Health::Ok,
                "zero by construction",
            ),
            // Urgent mail exists and none of it is recorded mid-turn. The one real suspicion.
            case(
                Lane::Urgent,
                true,
                None,
                0,
                3,
                Health::Warn,
                "3 urgent message(s) exist",
            ),
        ];
        for c in &cases {
            let got = lane_check(
                c.lane,
                c.last,
                now,
                c.installed,
                c.pre_ledger,
                c.urgent_sent,
            );
            assert_eq!(
                got.name,
                c.lane.check_name(),
                "a lane must report under its own row name"
            );
            assert_eq!(
                got.health,
                c.health,
                "{} / installed={} / last={:?} / pre={} / urgent={}: {}",
                c.lane.as_str(),
                c.installed,
                c.last,
                c.pre_ledger,
                c.urgent_sent,
                got.detail
            );
            assert!(
                got.detail.contains(c.needle),
                "expected {:?} in: {}",
                c.needle,
                got.detail
            );
        }
        assert_ne!(
            Lane::Sweep.check_name(),
            Lane::Urgent.check_name(),
            "two lanes sharing a row name would re-merge what schema 18 split"
        );
    }
}

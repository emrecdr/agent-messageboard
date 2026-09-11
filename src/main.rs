//! Thin binary: parse arguments, call into the library, map errors to exit codes.
//!
//! No logic lives here. That is what lets the tests exercise real code paths rather than
//! shelling out for every assertion, and it is why `amb`'s behaviour can be tested without a
//! process at all — except where the point *is* the process, as in the concurrency tests.

use amb::JSON_CONTRACT;
use amb::address;
use amb::claims;
use amb::db;
use amb::delivery;
use amb::doctor;
use amb::error::Error;
use amb::hooks;
use amb::identity;
use amb::memory;
use amb::messages::{self, Outgoing};
use amb::sent;
use amb::status;
use clap::{Parser, Subcommand};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "amb",
    version = amb::version::banner(),
    about = "Message bus for concurrent agent sessions"
)]
struct Cli {
    /// Emit machine-readable JSON. Global, so an agent never has to remember which subcommands
    /// support it.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Send a message. The only write path — there is deliberately no outbox (D10).
    Send {
        /// `alice`, `alice@nestwatch`, `@nestwatch`, or `@` for everyone in this project.
        to: String,
        /// One line, shown in every inbox and banner. The body carries the substance.
        #[arg(long)]
        subject: String,
        /// The message. Use --body-file for anything multi-line.
        #[arg(long, required_unless_present = "body_file")]
        body: Option<String>,
        /// Read the body from a file, or from stdin with `-`.
        ///
        /// A body composed on the command line has to survive shell quoting, which is the
        /// highest-friction part of the client contract and the likeliest way to mangle a
        /// message. This is the escape hatch.
        #[arg(long, conflicts_with = "body")]
        body_file: Option<String>,
        /// A lowercase tag ([a-z0-9_-], max 20): note, question, proposal, or your own.
        /// Anything but "note" is shown in the header, e.g. `#7 [direct·question]`.
        #[arg(long, default_value = "note")]
        kind: String,
        /// Join an existing conversation by its thread id. Rarely needed — `reply` threads
        /// automatically; this is for starting a *new* message into an old thread.
        #[arg(long)]
        thread: Option<String>,
        /// Stable caller-supplied id. Sending twice with the same one delivers once (D6).
        #[arg(long = "id")]
        ext_id: Option<String>,
        /// Retract an earlier message of your own: it stops being auto-injected (D140).
        ///
        /// **Nothing is erased.** `amb inbox` still lists it and `amb read` still shows it in
        /// full; only the delivery path skips it, exactly as D96 expires a broadcast without
        /// touching what `inbox` returns. The retraction is recorded beside the message rather
        /// than replacing it, because D98 refuses to alter stored content.
        ///
        /// Only your own messages — superseding someone else's would be the first thing on this
        /// board that blocks (D5).
        #[arg(long)]
        supersedes: Option<i64>,
        /// Cite a file by a verifiable reference instead of pasting it (D142). Repeatable.
        ///
        /// Appends the path, exact size, and a sha256 to the body; the bytes never touch the board.
        /// The reader checks it with `sha256sum <path>` — a match is the same file you sent, a
        /// mismatch is a citation that went stale. An unreadable path is an error, not a silent drop.
        #[arg(long)]
        attach: Vec<String>,
        /// Deliver this message mid-turn, interrupting the recipient's current work (D143).
        ///
        /// Default off. Without it, the message waits until the recipient's agent is idle — its
        /// turn ends — so it never breaks their visible process; `amb inbox` and the `Stop` sweep
        /// still show it. Reserve `--urgent` for genuinely time-critical mail (a peer about to edit
        /// a file you just broke), the way a phone reserves its interrupting alert level.
        #[arg(long)]
        urgent: bool,
    },
    /// Show messages addressed to this agent or broadcast to its project.
    Inbox {
        /// Hide messages this agent has already acknowledged with `amb read`.
        #[arg(long)]
        unread: bool,
        /// Only mail from this sender — a display name or an agent id.
        #[arg(long, value_name = "AGENT")]
        from: Option<String>,
        /// Only mail whose sender set this --kind. `note` is the default, so it is a real value.
        #[arg(long, value_name = "KIND")]
        kind: Option<String>,
        /// How many messages to list, newest first. 0 lists all of them. Default 25.
        ///
        /// Bodies are previewed in either case — `amb read <id>` is what returns one whole.
        ///
        /// **A list view, unlike `amb read <id>`, and that difference had no spelling** (D137).
        /// Uncapped, this command measured 265,949 characters on the live board — 12.8× the
        /// number D24 called a defect on the injection path — because nothing bounds the count
        /// and `messages` has no retention. The messages are still there: `--limit 0` renders
        /// every one, and narrowing with `--unread`, `--from`, `--kind` or bare words is the
        /// answer that keeps working as the board grows.
        #[arg(long, value_name = "N", default_value_t = delivery::INBOX_MAX_RENDERED)]
        limit: usize,
        /// Words that must ALL appear, each in a subject or a body: `amb inbox disk cargo`.
        #[arg(value_name = "TERM")]
        terms: Vec<String>,
    },
    /// Acknowledge messages. The only thing that marks one read (D9).
    Read {
        /// One or more ids — or `--all` for everything unread. Acknowledging sixty messages
        /// used to mean sixty invocations.
        #[arg(required_unless_present = "all")]
        ids: Vec<i64>,
        /// Acknowledge everything currently unread.
        #[arg(long, conflicts_with = "ids")]
        all: bool,
    },
    /// Reply to a message, keeping its thread. A reply to a broadcast goes to its sender.
    Reply {
        /// The message being answered, from `inbox` or the banner.
        id: i64,
        /// The answer. Goes to that message's sender, on its thread.
        ///
        /// Use `--body-file` for anything multi-line, exactly as `send` does.
        #[arg(long, required_unless_present = "body_file")]
        body: Option<String>,
        /// Read the answer from a file, or from stdin with `-`.
        ///
        /// **`send` had this and `reply` did not, which is backwards** (U10). A reply is the
        /// longer message of the two — it quotes, it explains, it carries a decision — and it is
        /// the one an agent writes most often. The asymmetry was found by hitting it: a session
        /// composing a long answer to a field report about `--body-file` was refused by the very
        /// command it was answering with. `read_body` was already shared; only the flag was
        /// missing.
        #[arg(long, conflicts_with = "body")]
        body_file: Option<String>,
        /// Retract an earlier message of your own: it stops being auto-injected (D140).
        ///
        /// **Nothing is erased.** `amb inbox` still lists it and `amb read` still shows it in
        /// full; only the delivery path skips it, exactly as D96 expires a broadcast without
        /// touching what `inbox` returns. The retraction is recorded beside the message rather
        /// than replacing it, because D98 refuses to alter stored content.
        ///
        /// Only your own messages — superseding someone else's would be the first thing on this
        /// board that blocks (D5).
        #[arg(long)]
        supersedes: Option<i64>,
        /// Cite a file by a verifiable reference instead of pasting it (D142). Repeatable.
        ///
        /// Same as `send --attach`: appends the path, exact size, and a sha256 the reader checks
        /// with `sha256sum`. The bytes never touch the board; an unreadable path is an error.
        #[arg(long)]
        attach: Vec<String>,
        /// Deliver this reply mid-turn (D143). Default off — it waits for the recipient's idle
        /// moment, the same as `send --urgent`.
        #[arg(long)]
        urgent: bool,
    },
    /// Show a whole conversation, oldest first, from any message in it.
    ///
    /// **Marks nothing read.** `amb read` is the only thing that does (D9), and following a thread
    /// to decide whether it concerns you is exactly the case where acknowledging it would be
    /// wrong. Not scoped to your own inbox either: a thread spanning three agents is not visible
    /// in any single one, and being able to read the conversation you were replied into is the
    /// point.
    Thread {
        /// Any message in the thread — the root, or a reply, or the newest.
        id: i64,
    },
    /// Record a display name for this session. Optional — every command registers (D12).
    Register {
        /// The name peers will use to address you, e.g. `amb send alice ...`. Omit for a
        /// readable auto-name derived from this directory.
        #[arg(long)]
        name: Option<String>,
    },
    /// Take an advisory claim on a path. Never blocks; reports any conflict (D5, D14).
    Claim {
        /// A file, or a directory prefix like `src/auth/` covering everything beneath it.
        path: String,
        /// Why, in a few words, so a peer can judge whether to wait or interrupt.
        #[arg(long)]
        intent: Option<String>,
        /// How long, e.g. 30m, 4h, 2d. Defaults to 4h; re-claiming extends it.
        #[arg(long)]
        ttl: Option<String>,
    },
    /// Release a claim held by this agent.
    Release {
        /// The claimed path, as `amb claims` shows it.
        path: String,
    },
    /// Show who holds what. Expired rows are shown too unless --live.
    Claims {
        /// Another project's claims. Defaults to this project.
        #[arg(long)]
        project: Option<String>,
        /// Every project on this machine, not just yours.
        ///
        /// **Because the default answers a narrower question than it looks like it answers**
        /// (U11). A session ran `amb claims`, saw the one holder its own project had, and
        /// reported twice that nobody uses claims — a number the command guaranteed rather than
        /// observed. The board actually held 173 rows across 14 holders at that moment.
        #[arg(long)]
        all: bool,
        /// Hide claims that have already lapsed. Filters the *selection*, so `--json` too.
        #[arg(long)]
        live: bool,
        /// Spell out the lapsed rows instead of collapsing them into a count.
        ///
        /// **A display flag, not a filter** (D147). The default still *selects* every row —
        /// `--json` is byte-identical, and `--live` still means what it meant — but the human
        /// listing spells out the live holds and reports the lapsed ones as one line. Measured on
        /// the real board: 25 rows, of which 3 were live. A lapse still degrades into a lead
        /// (D13, R1); the lead is one flag away and its existence is announced rather than
        /// inferred.
        #[arg(long)]
        all_time: bool,
        /// One row per claim instead of one line per holder-and-directory.
        #[arg(long)]
        raw: bool,
        /// How many claims to list, newest first. 0 lists all of them. Default 50.
        ///
        /// The same bound `amb inbox` carries (D137). Claims accumulate faster than mail — one
        /// per file any agent edits, and expiry is a read-time filter with no reaper — so this
        /// listing was the largest agent-facing surface on the board once the inbox was capped.
        /// `--live` is usually the better answer: it hides lapsed rows rather than counting them.
        #[arg(long, value_name = "N", default_value_t = claims::MAX_LISTED)]
        limit: usize,
    },
    /// Block until mail arrives. Backs `monitor` delivery mode; run it under a Monitor tool.
    Watch {
        /// Give up after this many seconds and exit successfully with nothing.
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
        /// How often to re-check, in milliseconds.
        ///
        /// **Floored, because zero is a busy loop and the caller is usually a model.** The wait is
        /// `sleep(poll)` around a real query, so `--poll 0` sleeps for nothing and re-runs
        /// `deliverable()` as fast as the process can issue it — for the whole timeout, against
        /// the board every other session on this machine is using. The banner tells agents to run
        /// `amb watch --timeout 300 --json`, and a number in a banner is a number that gets tuned.
        /// Rejected by clap at parse time, which is already exit 64's contract.
        #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u64).range(messages::MIN_POLL_MS..))]
        poll: u64,
    },
    /// Install the delivery hooks into the host CLI's settings file (D9).
    Install {
        /// Which agent CLI to install into: `claude-code` (default) or `gemini-cli`.
        ///
        /// Each writes into its own settings file with its own event vocabulary (D111). The
        /// board itself is shared, so a Gemini session and a Claude session reach each other —
        /// and reach each other's projects — without either knowing the other's vendor.
        #[arg(long, default_value = "claude-code")]
        vendor: String,
        /// session = at session start only · turn = also between turns · monitor = also blocking.
        #[arg(long, default_value = "turn")]
        mode: String,
        /// Show the change without writing it.
        #[arg(long)]
        dry_run: bool,
        /// Also install the memory hooks, as their own entry with their own timeout.
        ///
        /// Off by default: this is an experiment, and `PreToolUse` fires on every file tool call.
        /// **Omitting it preserves whatever is already installed** — use `--no-memory` to remove
        /// them. It described the complete desired hook state until D69's failure, where a plain
        /// `amb install` for an unrelated mode change silently removed all three entries and weeks
        /// of evidence accumulated from a feature that was switched off.
        #[arg(long)]
        memory: bool,
        /// Remove the memory hooks, leaving the delivery hooks installed.
        ///
        /// The explicit spelling of what omitting `--memory` used to do by accident.
        #[arg(long, conflicts_with = "memory")]
        no_memory: bool,
    },
    /// Remove the delivery hooks, leaving other tools' hooks untouched.
    Uninstall {
        /// Which agent CLI to remove them from.
        #[arg(long, default_value = "claude-code")]
        vendor: String,
        /// Show the change without writing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Internal: invoked by the installed hooks. Never fails, never blocks a session.
    #[command(hide = true)]
    Hook {
        /// The installed entry: session, turn or monitor for delivery, memory for the
        /// memory lanes (D41 registers those as their own entry, so the mode names it).
        mode: String,
    },
    /// Record and recall what past sessions learned. Needs `AMB_VAULT` — unset means off.
    Memory {
        #[command(subcommand)]
        what: MemoryCommand,
    },
    /// Write a markdown snapshot of the board to a file, for a reader that cannot open it.
    ///
    /// **Not a delivery**: nothing is marked read, and the path must be outside every repository
    /// (D11). Exists to answer one question cheaply — whether reading the board changes what a
    /// separate assistant says — before anything is built to serve it properly.
    Snapshot {
        /// Where to write it. No default: `amb` does not choose where to put a file (D35's rule).
        path: String,
        /// Include mail already read, not just unread.
        #[arg(long)]
        all: bool,
    },
    /// Report what is wrong with this installation, especially what fails silently.
    ///
    /// Assembles facts the library already computes. Always exits 0 — it reports a diagnosis, it
    /// is not itself a failure — so `--json` carries the verdict in `worst`.
    Doctor,

    /// What the board is doing: delivery, claims, and what is failing silently (D123).
    ///
    /// The receipt for the three surfaces that had none. `amb memory status` has carried one since
    /// D42; messaging, claims and delivery had no ledger at all, so whether a shipped change to
    /// any of them worked could only be answered by hand-querying SQLite.
    Status,

    /// What happened to the mail *this session sent* — the sender's half of the receipt (D139).
    ///
    /// A separate command rather than a `--status --mine` flag: `status` answers *is the board
    /// healthy* and most of its fields are board-wide, so a flag would leave a dozen of them
    /// rendering something the caller did not ask about. That is D137's defect — one renderer
    /// serving two acts — and it was fixed in this codebase the same week.
    Sent,
    /// List agents known to the board.
    Agents {
        /// Another project's roster. Defaults to this project.
        #[arg(long)]
        project: Option<String>,
        /// Only agents whose process still exists.
        #[arg(long)]
        live: bool,
    },
}

/// The memory surface.
///
/// A subcommand tree rather than four top-level verbs, because this is an experiment behind a
/// kill switch and its commands should read as one thing that can be switched off. `amb memory`
/// with no vault configured fails with the variable's name in the message, never silently.
#[derive(Subcommand)]
enum MemoryCommand {
    /// Record one thing this session learned.
    Observe {
        /// One line. This becomes the note's filename and the line an injection renders.
        #[arg(long)]
        title: String,
        /// What was learned, in prose. Wrap anything sensitive in `<private>…</private>`.
        #[arg(long)]
        learned: String,
        /// Repo-relative paths this concerns — the primary retrieval key.
        #[arg(long, value_delimiter = ',')]
        files: Vec<String>,
        /// Ids of notes that prompted this one. **This echo is the whole measurement.**
        #[arg(long, value_delimiter = ',')]
        cites: Vec<String>,
        /// Retire an earlier note this one contradicts.
        #[arg(long)]
        supersedes: Option<String>,
        /// How binding this is: `advice` (default), `decision`, or `rule`. Ranks it ahead of
        /// others under the injection cap. Never denies anything (D52, D64).
        #[arg(long, default_value = "advice")]
        force: String,
        /// This is another sighting of an existing candidate — the plan's dedup affordance.
        /// Replaces fuzzy matching with a checkable record; a miss makes a visible duplicate
        /// rather than a silent wrong merge.
        #[arg(long)]
        same_as: Option<String>,
        /// Record against another project. Defaults to this one.
        #[arg(long)]
        project: Option<String>,
    },
    /// Record that a note changed what you did, without writing a new one.
    ///
    /// **The receipt could only ever be written as a side effect of authoring, and that biases it
    /// against its own best case.** `observe --cites` is the only way to say a note helped, so a
    /// session whose question a note answered completely — leaving nothing new to record — writes
    /// no note and therefore no citation. D59 retires the injection layer on that ratio. This is
    /// the same event through the same ledger, reachable when there is nothing to add.
    Cite {
        /// Note ids, as an injection renders them and as `--cites` accepts them.
        ids: Vec<String>,
    },
    /// Search the vault yourself.
    Recall {
        /// Matched against titles and excerpts. Omit to list the most recent.
        query: Option<String>,
        /// What is known about one path, in any project on this machine.
        #[arg(long)]
        file: Option<String>,
        /// Answer the cross-repo question explicitly: who touched this path, in any repo here.
        /// Foreign results first, because the local ones you already had.
        #[arg(long, requires = "file")]
        across_repos: bool,
        /// Search one other project's notes instead of this project's.
        #[arg(long)]
        project: Option<String>,
        /// Every project, not just this one.
        #[arg(long, conflicts_with = "project")]
        all_projects: bool,
        /// Floored at 1: `--limit 0` returned nothing, which is indistinguishable from a search
        /// that missed — the distinction D89 exists to make.
        ///
        /// **`amb inbox` and `amb claims` spell the same flag the opposite way, deliberately**
        /// (D137): there `0` means *unlimited*, because an unbounded list is a coherent request
        /// and nothing is being distinguished. Here it is refused. Both are right and neither
        /// used to name the other, so an agent taught `--limit 0` by the inbox hidden-count line
        /// would type it here and get exit 64 with no idea why. See `delivery::Limits::list_of`.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..))]
        limit: u64,
        /// Who is asking: `session` (default), `integration`, or `probe`.
        ///
        /// **A tool that fans a task out into one search per keyword should say so.** The devt
        /// bridge issues up to six searches per lane call, and that traffic can never cite a
        /// note — so counted as a person's question it makes recall look like it is missing when
        /// it is only being swept. `query.rs` names this ledger as the condition for adopting
        /// FTS5, which is why the distinction is data rather than inference.
        ///
        /// The default is `session` because that is the conservative miss: an integration that
        /// forgets to label itself inflates the human count rather than hiding behind a machine
        /// one, and `amb memory status` prints the split so the mistake is visible.
        ///
        /// **`probe` is for testing recall itself, and it is named here because it was already
        /// possible and undocumented.** This is a free-text field, so any label works and always
        /// has — which made `probe` a mechanism nobody could reach, the shape D91 records. It
        /// earns a name because the traffic is *systematically unrepresentative*: a session
        /// checking whether the matcher is broken picks queries it expects to FAIL. Four such
        /// probes went into this board as `session` while their own finding was being written
        /// up, three of them chosen to miss, moving the human ratio from 64/142 to 65/146 in the
        /// direction that flattered the investigation. Labelling is the fix; deleting the rows is
        /// not, because a ledger edited until it reads well is what D87 refuses.
        #[arg(long, default_value = memory::ORIGIN_SESSION)]
        origin: String,
    },
    /// Record that something was noticed again — the three-strikes ledger (Phase 2, D49).
    Derive {
        /// Slug of the candidate. Reuse it to add a strike; a new one starts a candidate.
        slug: String,
        /// The title the candidate would be promoted under. Reused across strikes.
        #[arg(long)]
        title: String,
        /// What was noticed this time. One line of it goes into the ledger.
        #[arg(long)]
        note: String,
        /// Files this strike touches, comma-separated. Joins the candidate's file set.
        #[arg(long, value_delimiter = ',')]
        files: Vec<String>,
    },
    /// Candidates and how close each is to being offered.
    Candidates {
        /// Only those at the threshold and not declined since their last derivation.
        #[arg(long)]
        ready: bool,
    },
    /// Promote one candidate. **One at a time, and it shows you the derivations first.**
    Promote {
        /// A candidate id, e.g. `candidate/auth-lock-ordering`.
        id: String,
        /// Record that you declined it. Not re-offered until it derives again.
        #[arg(long, conflicts_with = "yes")]
        decline: bool,
        /// Refuse it **permanently**, and refuse anything matching `--phrases` with it.
        ///
        /// Stronger than `--decline`, and deliberately dearer: a decline silences this one
        /// candidate until it derives again, while a rejection also suppresses candidates nobody
        /// has written yet. `--phrases` is required for exactly that reason — the phrases are
        /// what a rejection costs, and deriving them from the title would make the strong
        /// statement as cheap as the weak one.
        #[arg(long, conflicts_with_all = ["yes", "decline"], requires = "phrases")]
        reject: bool,
        /// What this rejection refuses, comma-separated. Matched case-insensitively against a
        /// candidate's title and the notes under its derivations.
        #[arg(long, value_delimiter = ',', requires = "reject")]
        phrases: Vec<String>,
        /// Confirm. Without this the offer is shown and nothing is written.
        #[arg(long)]
        yes: bool,
        /// Overrule where the ledger would file it: `nest`, `#rust`, or `@@`. The evidence
        /// decides by default; this is for when it decides wrong (D82).
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
        /// Promote something obviously important on first sight, without waiting for three
        /// derivations. **Frequency favours trivia, so judgement needs an override** — and this
        /// is the override, which is why it still requires --yes.
        #[arg(long)]
        direct: bool,
    },
    /// Publish a project's decisions into the repository they govern (Phase 3, D49).
    Export {
        /// Defaults to this project.
        project: Option<String>,
        /// Where the repository is. Defaults to the current one.
        #[arg(long)]
        repo: Option<String>,
        /// Report drift and exit non-zero instead of writing. Wire this into CI.
        #[arg(long)]
        check: bool,
    },
    /// Record what a session did, from its transcript. **No model involved** (Phase 4b).
    Capture {
        /// Transcript to read. Defaults to `$CLAUDE_CODE_TRANSCRIPT_PATH` when set.
        #[arg(long)]
        transcript: Option<String>,
        /// A one-line summary. On a `Stop` hook this is `last_assistant_message`, which the
        /// reference says to prefer over the transcript — that file is written asynchronously and
        /// may not yet contain the turn a hook is firing on.
        #[arg(long)]
        summary: Option<String>,
    },
    /// Retire candidates that went 30 days without a new derivation.
    Expire,
    /// Show what a note replaced and what replaced it, walking the supersession chain.
    ///
    /// `amb` could retire a note and then not say why or what took its place — the edge was in the
    /// file and nowhere queryable (D63).
    History {
        /// A note id: `project/slug`, or `kind/slug` for a pattern.
        id: String,
    },
    /// Bring the index in step with the vault, and report what the notes say that cannot be true.
    ///
    /// Incremental: files whose mtime the index already knows are skipped, so this is not a
    /// forced rebuild — which is why D67's repair had to clear `mtime` rather than the derived
    /// column it wanted rebuilt.
    ///
    /// This walks every kind and every project, unbounded, because a person is waiting at a
    /// terminal. The `SessionStart` hook does *not* run it: it calls `sync_dir` for this
    /// project's observations alone, capped at `AUTO_INDEX_LIMIT`, because a full re-read every
    /// session would be unmeasured work inside D9's timing guarantee.
    Index,
    /// How much of what sessions actually edit is covered by a note. Read-only.
    Coverage {
        /// Which project to measure. Defaults to this one.
        #[arg(long)]
        project: Option<String>,
    },
    /// Is this actually capturing, and is anything injected ever used?
    Status {
        /// Window for the citation ratio, in days. Overrides the open measurement window;
        /// omit to use that, or `--all-time` for everything ever recorded.
        #[arg(long, conflicts_with = "all_time")]
        days: Option<u32>,
        /// Ignore the measurement window and count every event on the board.
        #[arg(long)]
        all_time: bool,
    },
    /// When D59's measurement window opened, and opening it (D87).
    Window {
        /// Start the window now. Refuses if one is already open.
        #[arg(long)]
        open: bool,
        /// Restart an already-open window, discarding what it had measured so far.
        ///
        /// Refused alongside `--open`: the two ask for opposite things about an existing window,
        /// and silently preferring one would discard a measurement nobody asked to discard.
        #[arg(long, conflicts_with = "open")]
        reopen: bool,
    },
}

/// Whether this process was invoked as a hook, decided from raw argv.
///
/// **Needed because the answer is required *before* the arguments parse** (D97). `hook_main`'s
/// exit-0 guarantee lives downstream of `Cli::parse`, so a malformed hook invocation never reaches
/// it — clap exits the process first, and clap's failure code is 2, the one code Claude Code reads
/// as *block*. On `Stop` that prevents the session from stopping.
///
/// Deliberately the first positional and nothing cleverer. `plan_install` writes
/// `<exe> hook <mode>`, so the token is at a known place; matching it anywhere in argv would let
/// `amb send bob --body hook` silence a real usage error.
fn invoked_as_hook() -> bool {
    std::env::args_os().nth(1).is_some_and(|a| a == "hook")
}

/// Die quietly when the reader of our stdout goes away, the way every other unix CLI does.
///
/// Rust's runtime sets `SIGPIPE` to `SIG_IGN` before `main`, so a closed pipe surfaces as an
/// `EPIPE` from `println!`, which panics: `amb inbox | head -1` exited **101** and printed a Rust
/// backtrace notice into the tool result of whichever agent ran it. Reproduced against a copy of
/// the real board — it needs output larger than the 64 KiB pipe buffer, which is why a small
/// fixture never showed it.
///
/// **Not applied to a hook invocation, and that exemption is the whole subtlety.** Restoring the
/// default disposition makes the process die *by signal 13* rather than exit; for an ordinary
/// command that is correct, but D9 requires that a hook always exits 0 whatever happens, and a
/// process killed by a signal has no exit code at all. [`invoked_as_hook`] answers this from raw
/// argv, before any parsing, so the decision is made on the same evidence D97 uses.
///
/// `hook_safety` pins both halves: the exemption is proven by a test, not assumed.
#[cfg(unix)]
fn restore_default_sigpipe() {
    if invoked_as_hook() {
        return;
    }
    // SAFETY: `signal(2)` with `SIG_DFL` on `SIGPIPE` restores the disposition the process was
    // born with. It touches no memory this program owns, is async-signal-safe, and is the
    // documented way for a CLI to opt out of Rust's `SIG_IGN`. Called once, before any thread
    // exists.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_default_sigpipe() {}

fn main() -> ExitCode {
    restore_default_sigpipe();
    // **`try_parse`, not `parse`, and the reason is D9 rather than tidiness** (D97). `parse`
    // terminates the process itself on a bad argument, so neither branch below can run.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // `--help` and `--version` are modelled as errors by clap and are not failures. Its own
        // `use_stderr` is the discriminator: real errors go to stderr, these two to stdout.
        Err(e) if !e.use_stderr() => {
            let _ = e.print();
            return ExitCode::SUCCESS;
        }
        // A hook with arguments this build cannot parse — an entry written by another version,
        // or edited by hand. **Silent, and exit 0**, exactly as every other hook failure is
        // (D9). Saying nothing is right here for the same reason it is in `hook_main`: this runs
        // inside somebody else's session and mail delivery must never break one.
        Err(_) if invoked_as_hook() => return ExitCode::SUCCESS,
        Err(e) => {
            // **A caller that asked for JSON gets JSON here too**, for the identical reason the
            // runtime-error path below says so in its own comment. That path was right and this
            // one was not, which left `--json` meaning nothing on the *commonest* error the tool
            // has: every mistyped flag and missing option answered a machine caller with prose on
            // stderr and an empty stdout. Exit 64 was already correct (D97); the surface was not.
            //
            // `json_requested` reads the raw arguments because `try_parse` has just failed and
            // there is no `Cli` to ask — see its docstring for the bounded residual that carries.
            let message = e.to_string();
            let mut lines = message.lines().map(str::trim).filter(|l| !l.is_empty());
            let head = lines.next().unwrap_or("invalid arguments");
            if amb::error::json_requested(std::env::args()) {
                print_json(&serde_json::json!({
                    "error": {
                        "kind": "usage",
                        "message": head.strip_prefix("error: ").unwrap_or(head),
                        "causes": lines.collect::<Vec<_>>(),
                    },
                    "exit_code": amb::error::exit::USAGE,
                }));
            }
            // Always on stderr as well, exactly as below: the human at a terminal is a caller too,
            // and clap's rendering carries the usage block that says what to type instead.
            let _ = e.print();
            return ExitCode::from(amb::error::exit::USAGE);
        }
    };

    // Intercepted before anything else. A hook runs in *every* session on this machine, so it
    // must never fail, never block and never create state for a user who does not use the board.
    if let Command::Hook { ref mode } = cli.command {
        return hook_main(mode);
    }

    let json = cli.json;
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // A caller that asked for JSON gets JSON here too, on stdout where its parser is
            // already looking. Prose on stderr left it with an empty stream and nothing to read.
            if json {
                print_json(&serde_json::json!({
                    "error": {
                        "kind": e.kind(),
                        "message": e.to_string(),
                        "causes": e.causes(),
                    },
                    "exit_code": e.exit_code(),
                }));
            }
            // Always on stderr as well: the human reading a terminal is a caller too, and the
            // full chain matters because the underlying SQLite or IO error is usually the part
            // that says what to do about it.
            eprintln!("amb: {e}");
            for cause in e.causes() {
                eprintln!("  caused by: {cause}");
            }
            ExitCode::from(e.exit_code())
        }
    }
}

/// `--vendor` as a descriptor, or the usage error naming what it could have been.
///
/// One spelling for both `install` and `uninstall`: they had two, and the difference was not a
/// decision — `install` listed the known ids and `uninstall` said only "unknown vendor", so the
/// half of the pair likelier to be typed under time pressure was the half that helped less.
/// Which ids exist is [`amb::vendors::known_ids`]'s to answer, not this file's (D78).
fn resolve_vendor(id: &str) -> Result<&'static amb::vendors::Vendor, Error> {
    amb::vendors::by_id(id).ok_or_else(|| Error::BadArgument {
        flag: "--vendor",
        input: id.to_string(),
        reason: format!("unknown vendor; known: {}", amb::vendors::known_ids()),
    })
}

fn run(cli: Cli) -> Result<(), Error> {
    // Hook management touches a vendor's own settings file, never the board. Handled before
    // the database is opened, so `amb install` does not create one — the hooks then stay inert
    // for every session on the machine until somebody actually sends something (D9).
    match cli.command {
        Command::Install {
            ref mode,
            ref vendor,
            dry_run,
            memory,
            no_memory,
        } => {
            let memory = match (memory, no_memory) {
                (true, _) => hooks::MemoryPlan::Add,
                (_, true) => hooks::MemoryPlan::Remove,
                // `conflicts_with` makes the both-flags case unreachable, so the default arm is
                // the ordinary one: neither flag preserves what is there (D69).
                _ => hooks::MemoryPlan::Keep,
            };
            let v = resolve_vendor(vendor)?;
            let mode = hooks::Mode::parse(mode).ok_or_else(|| Error::BadArgument {
                flag: "--mode",
                input: mode.clone(),
                reason: "expected session, turn or monitor".into(),
            })?;
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "amb".to_string());
            let path = hooks::settings_path(v)?;
            // The whole read-plan-write cycle lives in the library, where it is testable and
            // where its retry loop is not logic sitting in the binary (D78, D99).
            let done = hooks::apply(&path, dry_run, |cur| {
                hooks::plan_install(cur, &exe, mode, memory, v)
            })?;
            return report_plan(&cli, &path, &done, dry_run, mode.as_str());
        }
        // `doctor` runs before identity is resolved, because **a session with no identity is one
        // of the misconfigurations it exists to report**. It reached `identity::resolve` only by
        // falling through to the common path, so the one contract D73 states — and CLAUDE.md, the
        // README, DESIGN.md and OPEN-QUESTIONS.md all repeat — was false in precisely the case a
        // person runs `doctor` to diagnose. Every judgement still lives in `amb::doctor`; this
        // prints (D70, D78).
        Command::Doctor => {
            let report = doctor::gather(db::now()?, None);
            if cli.json {
                print_json(&report.to_json());
            } else {
                for c in &report.checks {
                    println!("{}  {:<14}  {}", c.health.glyph(), c.name, c.detail);
                }
            }
            return Ok(());
        }
        Command::Uninstall {
            ref vendor,
            dry_run,
        } => {
            let v = resolve_vendor(vendor)?;
            let path = hooks::settings_path(v)?;
            let done = hooks::apply(&path, dry_run, hooks::plan_uninstall)?;
            return report_plan(&cli, &path, &done, dry_run, "removed");
        }
        _ => {}
    }

    let mut me = identity::resolve()?;
    let mut conn = db::open()?;

    // Auto-registration, before anything else touches the board: a session that never called
    // `register` is still a first-class agent (D12).
    let explicit = match &cli.command {
        Command::Register { name } => name.as_deref(),
        _ => None,
    };
    // The effective name may differ from the computed default: a session that registered as
    // "alice" keeps that name on every later auto-registering call.
    let registration = identity::register(&conn, &me, explicit)?;
    me.name = registration.name.clone();

    match cli.command {
        Command::Send {
            ref to,
            ref subject,
            ref body,
            ref body_file,
            ref kind,
            ref thread,
            ref ext_id,
            supersedes,
            ref attach,
            urgent,
        } => {
            let body = with_attachments(read_body(body.as_deref(), body_file.as_deref())?, attach)?;
            let addr = address::parse(to)?;
            // Resolve the human-written name to an agent id *before* writing anything. An
            // unknown name must fail here rather than be stored as an undeliverable row.
            let rcpt = messages::resolve_recipient(&conn, &addr, &me)?;

            // A broadcast to a project nobody has ever registered in is accepted — `@project`
            // addresses a *place*, and a place may be occupied tomorrow (D17). But that argument
            // covers a project that does not exist *yet*, not a transposed letter in one that
            // does, so say so rather than swallowing it (D26).
            // Both arms warn now. The `Some` arm used to be `None` — a direct message to a
            // session that had exited days ago printed exactly what one to a live session prints.
            let warning = match &rcpt.agent_id {
                None => messages::broadcast_warning(&conn, rcpt.project.as_deref(), &me.project)?,
                Some(id) => messages::departed_recipient(&conn, id, db::now()?)?,
            };

            let id = messages::send(
                &mut conn,
                &me,
                &Outgoing {
                    to: &rcpt,
                    subject,
                    body: &body,
                    kind,
                    thread: thread.as_deref(),
                    ext_id: ext_id.as_deref(),
                    supersedes,
                    urgent,
                },
            )?;
            if cli.json {
                print_json(&serde_json::json!({
                    "sent": id, "to": to, "warning": warning,
                }));
            } else {
                println!("sent #{id} to {to}");
                if let Some(w) = &warning {
                    println!("  note: {w}");
                }
            }
        }

        Command::Inbox {
            unread,
            ref from,
            ref kind,
            limit,
            ref terms,
        } => {
            // Joined and re-split so `amb inbox "cargo clean"` and `amb inbox cargo clean` mean
            // the same thing. A shell decides which of those a user typed and the searcher did
            // not choose it; the splitting rule lives in `Filter::terms_of`, where it is tested.
            let filter = messages::Filter {
                from: from.clone(),
                kind: kind.clone(),
                terms: messages::Filter::terms_of(&terms.join(" ")),
            };
            let msgs = messages::inbox_matching(&conn, &me, unread, &filter)?;
            let narrowed = filter.describe();
            // **One `listing` feeds both branches, so text and `--json` cannot disagree about
            // what was hidden** (D137). Computed here rather than inside each branch because D33
            // records what it costs when a caller and a renderer each decide separately. The
            // `--limit 0` convention lives in `Limits::list_of`, not in this line.
            let limits = delivery::Limits::list_of(limit);
            let view = delivery::listing(&msgs, limits.messages);
            if cli.json {
                let items: Vec<_> = view.shown.iter().map(|m| m.to_json()).collect();
                print_json(&serde_json::json!({
                    "agent": me.name,
                    // **`count` is what this object carries and `total` is what exists** — the
                    // reason `JSON_CONTRACT` moved to 2. Before D137 they were the same number
                    // and `count` alone was honest; a reader that cached "count is my whole
                    // inbox" is now wrong, which is exactly the change D117's integer exists to
                    // let it notice. `body` is untouched and still whole: the count is capped
                    // here, never the field, so nothing a parser reads means something new.
                    "count": items.len(),
                    "total": view.total(),
                    "hidden": view.hidden,
                    "unread": view.unread,
                    "limit": limit,
                    // **The filter reaches the JSON too** (D132, one surface away and one day
                    // old). `count: 0` alone cannot tell a consumer whether the inbox is empty or
                    // whether its own filter matched nothing, and it is the parsing agent — not
                    // the person — that has no other way to find out.
                    "narrowed_by": narrowed,
                    "messages": items,
                }));
            } else {
                println!(
                    "{}",
                    delivery::render_inbox(
                        view,
                        &me.name,
                        &me.project,
                        narrowed.as_deref(),
                        limits.body,
                    )
                );
            }
        }

        Command::Read { ref ids, all } => {
            // **Show it, then acknowledge it — in that order** (U9). `read` is the obvious thing
            // to type when a banner says "1 unread", and it used to print `marked #1 read` and
            // nothing else: the body was never shown, and acknowledging had just dropped the
            // message out of `amb inbox --unread`, the view the primer teaches. Two sessions
            // reached for `--json | python3` to recover a message they had been told about and
            // never seen. Acknowledging is now a consequence of reading rather than a substitute
            // for it.
            //
            // Rendered through `delivery::render_inbox`, deliberately: it already quotes every
            // sender-written field and carries `UNTRUSTED`, so this adds a *caller*, not a
            // fourth renderer for the containment enumeration to fall behind (D90, M23).
            //
            // `--all` keeps the terse summary. It is the bulk verb — sixty acknowledgements at
            // once — and spelling sixty bodies into a context window is the opposite of what
            // the caller asked for.
            let shown = if all || cli.json {
                Vec::new()
            } else {
                ids.iter()
                    .filter_map(|i| messages::get(&conn, *i).ok())
                    .collect::<Vec<_>>()
            };
            let ids = if all {
                messages::mark_read_all(&mut conn, &me)?
            } else {
                messages::mark_read_many(&conn, &me, ids)?;
                ids.clone()
            };
            if cli.json {
                print_json(&serde_json::json!({ "read": ids, "count": ids.len() }));
            } else if ids.is_empty() {
                println!("nothing unread");
            } else {
                if !shown.is_empty() {
                    // `println!`, like the two sibling arms at `inbox` and `watch`. This was
                    // `print!` guarded by `if !block.ends_with('\n')` — a branch whose false arm
                    // is unreachable, because `render_inbox` ends `out.trim_end()`. Three callers
                    // of one renderer had three tail idioms, one of them defending against its
                    // own renderer's documented contract, and no mutation could redden the guard.
                    println!("{}", delivery::render_full(&shown, &me.name, &me.project));
                }
                let list: Vec<String> = ids.iter().map(|i| format!("#{i}")).collect();
                println!("marked {} read", list.join(" "));
            }
        }

        Command::Reply {
            id,
            ref body,
            ref body_file,
            supersedes,
            ref attach,
            urgent,
        } => {
            let body = with_attachments(read_body(body.as_deref(), body_file.as_deref())?, attach)?;
            let new_id = messages::reply(&mut conn, &me, id, &body, supersedes, urgent)?;
            if cli.json {
                print_json(&serde_json::json!({ "sent": new_id, "in_reply_to": id }));
            } else {
                println!("sent #{new_id} in reply to #{id}");
            }
        }

        Command::Register { ref name } => {
            let shown = name.clone().unwrap_or_else(|| me.name.clone());
            if cli.json {
                print_json(&serde_json::json!({
                    "id": me.id, "ref": identity::short_ref(&me.id),
                    "name": shown, "project": me.project,
                    // Absent on an ordinary registration. Named so a reader can tell two
                    // sessions apart rather than reading one continuous identity (D75).
                    "reclaimed_from": registration.reclaimed_from,
                }));
            } else {
                println!(
                    "{}",
                    identity::render_registered(&registration, &shown, &me.id, &me.project)
                );
            }
        }

        Command::Claim {
            ref path,
            ref intent,
            ref ttl,
        } => {
            let ttl = match ttl {
                Some(t) => Some(amb::duration::parse(t)?),
                None => None,
            };
            let taken = claims::take(
                &conn,
                &me,
                path,
                intent.as_deref(),
                ttl,
                claims::Source::Declared,
            )?;
            let at = db::now()?;
            if cli.json {
                print_json(&serde_json::json!({
                    "path": taken.path,
                    "renewed": taken.renewed,
                    "expires_at": taken.expires_at,
                    "conflicts": taken.conflicts.iter().map(|c| c.to_json(at)).collect::<Vec<_>>(),
                }));
            } else {
                println!("{}", claims::render_taken(&taken, at));
            }
        }

        Command::Release { ref path } => {
            let stored = claims::release(&conn, &me, path)?;
            if cli.json {
                print_json(&serde_json::json!({ "released": stored }));
            } else {
                println!("released {stored}");
            }
        }

        Command::Claims {
            ref project,
            all,
            live,
            all_time,
            raw,
            limit,
        } => {
            // `--all` is `None`: every project. **Conflict *detection* stays project-scoped and
            // that is not the same question** — claims store repo-relative paths, so `README.md`
            // in six projects is six different files, and warning their holders about each other
            // would be a false collision on the board's most-claimed name. This is the *survey*
            // view, and it exists because `amb claims` could only show a project whose name you
            // already knew (U11).
            let scope = if all {
                None
            } else {
                Some(project.as_deref().unwrap_or(&me.project))
            };
            // **Live by default, and `--all-time` is what widens it** (D147). Measured on the
            // real board the day this changed: 25 rows, of which 3 were live — 88% of the default
            // page described holds that had already ended. `claims.rs`'s own docstring had said
            // `--live` "is usually what you want" since before the cap existed, which is a
            // default arguing against itself.
            let all_rows = claims::list(&conn, scope, live)?;
            let at = db::now()?;
            // **One cap, applied before any branch, so all three describe the same set** — the
            // JSON rows, the `--raw` lines and the aggregate summary. Splitting it would let
            // `--json` and the text disagree about what was hidden, which is D33's failure and
            // the reason D137 put the same computation in one place.
            let view = claims::visible(&all_rows, delivery::Limits::list_of(limit).messages);
            let rows = view.shown;
            if cli.json {
                let items: Vec<_> = rows.iter().map(|c| c.to_json(at)).collect();
                print_json(&serde_json::json!({
                    // Same split as `inbox` and part of the same v2: `count` is what this object
                    // carries, `total` is what exists. See `amb::JSON_CONTRACT`.
                    "count": items.len(),
                    "total": view.total(),
                    "hidden": view.hidden,
                    "limit": limit,
                    "claims": items,
                }));
            } else if rows.is_empty() {
                println!("no claims");
            } else if raw {
                println!("{}", claims::render_raw(rows, at));
            } else {
                // **The lapsed rows are collapsed here and nowhere else** (D147). Selection is
                // untouched — `--json` above still carries every row it always did, so text and
                // JSON cannot disagree about what exists (D33, D137). What changes is that a
                // reader asking "who holds what" stops paying for 22 leads to find 3 holds.
                let (spelled, lapsed): (Vec<claims::Claim>, Vec<claims::Claim>) = if all_time {
                    (rows.to_vec(), Vec::new())
                } else {
                    rows.iter().cloned().partition(|c| c.is_live(at))
                };
                // Grouped when surveying the machine, flat when it is one project — the heading
                // is what stops six different `README.md` files reading as one collision.
                let lines = if all {
                    claims::summarise_by_project(&spelled, at)
                } else {
                    claims::summarise(&spelled, at)
                };
                for line in lines {
                    println!("{line}");
                }
                // **Collapsing that does not announce itself is a silence** (D89, D130). The
                // count is what keeps a lapse a *lead* rather than a disappearance, and it names
                // the way back to the detail.
                if !lapsed.is_empty() {
                    // **Names its denominator, because the line below names a different one.**
                    // Eyeballed against the real board: this printed `+ 42 lapsed` directly above
                    // `…42 older claim(s) not shown`, two unrelated counts that happened to
                    // coincide — one describing the rows that were listed and collapsed, the
                    // other the rows the cap never reached. Neither number was wrong and the pair
                    // was unreadable, which is the composition defect only real output shows
                    // (M24, M29). Saying "of the N listed" makes the two describe visibly
                    // different sets, which is question 1 of this project's own ratio rule.
                    println!(
                        "  + {} of the {} listed have lapsed — `--all-time` spells them out",
                        lapsed.len(),
                        rows.len()
                    );
                }
            }
            // **Outside the three *text* branches, so no rendering of claims can truncate
            // silently** — including `--raw`, which is one line per claim and the form the cap
            // bites hardest. What the line *says* is `Listed::hidden_notice`'s to decide; this
            // is only the sequencing, which is all D78 leaves to the binary.
            //
            // **`!cli.json` is load-bearing and was missing.** Written first as a bare
            // `if hidden > 0` after the whole `if/else` chain, it appended a prose line to the
            // JSON object — `trailing characters at line 2 column 3`, invalid on the one surface
            // D117 versions and a hook feeds straight to a model. The unit test could not see it
            // (the guard was in `main.rs`) and neither could any text assertion. The e2e test
            // that drives the binary found it on its first run, which is M20's whole argument:
            // count the layers, and suspect the outermost.
            if !cli.json
                && let Some(line) = view.hidden_notice()
            {
                println!("{line}");
            }
        }

        Command::Watch { timeout, poll } => {
            let found = messages::watch(
                &mut conn,
                &me,
                std::time::Duration::from_secs(timeout),
                std::time::Duration::from_millis(poll),
            )?;
            if cli.json {
                let items: Vec<_> = found.iter().map(messages::Message::to_json).collect();
                print_json(&serde_json::json!({ "count": items.len(), "messages": items }));
            } else if found.is_empty() {
                println!("no mail within {timeout}s");
            } else {
                // Through `render_inbox`, never a bare `println!` of sender-written fields. A
                // raw loop here was the fourth renderer of `sender`/`subject` — the exact hole
                // D90 closed in `render_inbox`, standing in this file because the enumeration
                // test can only redden for renderers it lists (its docstring says so). Routing
                // through the guarded renderer puts watch inside that enumeration instead of
                // beside it, and delivers the body, which the bare loop never did.
                // `println!`, like the `inbox` arm above: `render_inbox` trims its tail, and
                // `watch` is the monitor-mode primitive — a missing final newline concatenates
                // the last mail line with whatever the caller prints next (U6).
                println!("{}", delivery::render_full(&found, &me.name, &me.project));
            }
        }

        Command::Install { .. }
        | Command::Uninstall { .. }
        | Command::Hook { .. }
        | Command::Doctor => {
            unreachable!("handled before the board is opened")
        }

        Command::Memory { ref what } => run_memory(&cli, &conn, &me, what)?,

        Command::Snapshot { ref path, all } => {
            let me = identity::resolve()?;
            identity::touch(&conn, &me, None)?;
            // `inbox` is a plain SELECT. Nothing below marks anything delivered or read.
            let msgs = messages::inbox(&conn, &me, !all)?;
            let names = identity::render_snapshot_rows(&identity::list(&conn, None)?);
            let text = delivery::snapshot(&msgs, &names, &me.name, db::now()?, !all);
            let home = std::env::var("HOME").ok();
            delivery::write_snapshot(std::path::Path::new(path), &text, home.as_deref())?;
            // Bumped after the write, so a refused path does not count as an experiment that ran.
            db::bump(&conn, delivery::COUNTER_SNAPSHOT, db::now()?);
            let runs = db::counter(&conn, delivery::COUNTER_SNAPSHOT);
            if cli.json {
                print_json(&serde_json::json!({
                    "path": path, "messages": msgs.len(), "bytes": text.len(), "runs": runs,
                }));
            } else {
                println!("wrote {} message(s) to {path} (render #{runs})", msgs.len());
            }
        }
        // Counts only, and it takes no arguments on purpose. Every filter this could grow —
        // `--project`, `--since`, `--mine` — is a way to compute a number over a narrower
        // population than the sentence beside it describes, which is U11's defect and D74's. The
        // whole board is the one population every count here can honestly share.
        // Reuses `render_inbox` rather than growing a renderer of its own. Every field on these
        // lines is sender-written, so a new renderer would owe `quoted()`, `UNTRUSTED` and a row
        // in the enumeration test — three obligations M23 says a renderer added quietly will not
        // pay. A thread *is* a list of messages; there is nothing for a second renderer to say.
        Command::Thread { id } => {
            let found = messages::thread(&conn, &me, id)?;
            if cli.json {
                let items: Vec<_> = found.iter().map(|m| m.to_json()).collect();
                print_json(&serde_json::json!({
                    "count": items.len(),
                    "anchor": id,
                    "messages": items,
                }));
            } else {
                println!("{}", delivery::render_full(&found, &me.name, &me.project));
            }
        }

        Command::Status => {
            let b = status::gather(&conn)?;
            if cli.json {
                // **Moved into `status.rs`, and the move is the fix** (D78). Choosing what a key is
                // called decides what a parsing agent can see, which is logic, and it sat in the
                // one file the architecture rule says holds none. While it was split from
                // [`status::render`] it fell four fields behind — `acknowledged_unoffered` and the
                // three `global_*` counts — because two sessions each updated the renderer they
                // were looking at. `render_json` destructures `Board` exhaustively, so the next
                // field is a compile error rather than a key nobody notices is missing.
                print_json(&status::render_json(&b));
            } else {
                print!("{}", status::render(&b));
            }
        }

        Command::Sent => {
            // `resolve` rather than an argument: the question is "what happened to *my* mail", and
            // an agent selector would invite reading somebody else's receipt — a different feature
            // with a different argument, which nobody has asked for.
            let me = identity::resolve()?;
            let s = sent::gather(&conn, &me.id)?;
            if cli.json {
                print_json(&sent::render_json(&s));
            } else {
                print!("{}", sent::render(&s));
            }
        }

        Command::Agents { ref project, live } => {
            let rows = identity::list(&conn, project.as_deref())?;
            let at = db::now()?;
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|r| !live || r.appears_alive(at))
                .collect();
            // Reported unfiltered, deliberately: a collision is a property of the machine, and
            // `--project` or `--live` narrowing the roster must not narrow away the warning that
            // the name being narrowed on is ambiguous.
            let clashes = identity::collisions(&conn)?;
            if cli.json {
                let items: Vec<_> = rows.iter().map(|r| r.to_json(at)).collect();
                let clash_json: Vec<_> = clashes
                    .iter()
                    .map(|c| serde_json::json!({ "project": c.project, "roots": c.roots }))
                    .collect();
                print_json(&serde_json::json!({
                    "count": items.len(),
                    "agents": items,
                    "collisions": clash_json,
                }));
            } else {
                println!("{}", identity::render_roster(&rows, &clashes, at));
            }
        }
    }
    Ok(())
}

/// Apply or preview a hook plan, and say plainly what changed.
fn report_plan(
    cli: &Cli,
    path: &std::path::Path,
    done: &hooks::Applied,
    dry_run: bool,
    label: &str,
) -> Result<(), Error> {
    let plan = &done.plan;
    // **Said, never swallowed** (D99). An unlocked write still happens — a filesystem without
    // working advisory locks should not lose its install — but the one thing it must not do is
    // report the same success as a locked one. This edits the file that configures Claude Code
    // for every project on the machine.
    if cli.json {
        print_json(&serde_json::json!({
            "settings": path.display().to_string(),
            "mode": label,
            "added": plan.added,
            "removed": plan.removed,
            "changed": !plan.is_noop(),
            "dry_run": dry_run,
            "locked": done.locked,
            "lock_error": done.lock_error,
            "retries": done.retries,
        }));
        return Ok(());
    }
    print!("{}", hooks::render_applied(done, path, dry_run, label));
    Ok(())
}

/// Write one line to stdout on the hook path, discarding a write failure rather than panicking.
///
/// **`println!` panics on *any* stdout error, and D9 says a hook always exits 0.** Measured
/// before this existed: a `Stop` hook with an envelope larger than the pipe buffer, its reader
/// gone, exited **101** with a Rust backtrace notice on stderr — inside somebody else's session.
/// The two conditions are ordinary rather than exotic: a host that stops reading, or a caller
/// that closes the pipe early.
///
/// [`restore_default_sigpipe`] cannot help here, and that is why this is a second mechanism
/// rather than the same one. Restoring the default disposition kills the process with signal 13,
/// which has no exit code at all — trading a violation of D9 for a worse one. So a hook keeps
/// Rust's `SIG_IGN`, sees the `EPIPE` as an ordinary write error, and drops it.
///
/// The ordinary command path deliberately keeps `println!`: there a failed write *should* be
/// loud, and the common case is already quiet because the signal default is restored.
fn emit_hook_output(line: impl std::fmt::Display) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    // Explicit, because a `LineWriter` flushed by the exit handler would swallow the error in a
    // place this function cannot reason about.
    let _ = out.flush();
}

/// The hook entry point. Returns success in every circumstance, including failure.
///
/// D9 requires that mail delivery never break a session. That makes silence the correct
/// response to *any* problem here — a missing board, an unreadable database, a clock error.
/// Set `AMB_HOOK_DEBUG=1` to see why nothing was emitted.
fn hook_main(mode: &str) -> ExitCode {
    let mut raw = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut raw);
    let input: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);

    // A subagent gets silence for the same reason a Stop re-fire does below —
    // `hooks::is_subagent` carries the full story.
    if hooks::is_subagent(&input) {
        return ExitCode::SUCCESS;
    }

    // A Stop re-fire gets silence, whatever this hook has to say — answering the wake our own
    // output caused is a loop; `hooks::is_stop_refire` carries the full story. Mail is
    // unaffected: delivery is a log (D17), so anything not said on this firing is re-offered on
    // the next real event.
    if hooks::is_stop_refire(&input) {
        return ExitCode::SUCCESS;
    }

    // Memory is a separate entry in settings.json with its own timeout, so it is a separate
    // branch here: a memory layer that hangs must burn its own budget and take nothing with it.
    // D9's guarantee is structural, not a discipline (D41).
    let result = if mode == hooks::MEMORY_ARG {
        let r = hook_memory(&input);
        // The payload's id, for the same reason `hook_deliver` takes it (D113): a vendor that
        // exports no session variable would otherwise key every session's marker to the shared
        // pre-D108 name, and one healthy session's success would clear a broken one's count.
        let payload = hooks::payload_session_id(&input);
        // Consecutive, so one blip does not accumulate toward the threshold and a real outage
        // does.
        match &r {
            Ok(()) => amb::memory::note_success(payload),
            Err(_) => {
                amb::memory::note_failure(payload);
            }
        }
        r
    } else {
        hook_deliver(mode, &input)
    };
    // **Exit 0 and say nothing were one rule, and they are two.** D9 requires that a hook never
    // break a session; it does not require silence, and the success path a few lines down already
    // writes to stdout and exits 0. Conflating them made the one error that names a live,
    // machine-wide fault unreachable by the person it concerns (D58).
    //
    // Only the delivery hook speaks. A stale binary fails the memory hook identically, and both
    // are installed together, so reporting from both would say the same thing twice for one fault.
    if let Err(Error::SchemaVersion {
        ref path,
        found,
        expected,
    }) = result
        && mode != hooks::MEMORY_ARG
    {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "amb".to_string());
        let notice =
            delivery::stale_binary_notice(path, &exe, amb::version::banner(), found, expected);
        let (event, _) = hooks::event_and_vendor(&input);
        emit_hook_output(delivery::envelope(event, &notice));
    }
    if let Err(e) = result
        && std::env::var("AMB_HOOK_DEBUG").is_ok()
    {
        eprintln!("amb hook: {e}");
    }
    ExitCode::SUCCESS
}

/// Inject what past sessions recorded — at session start, and before a file is opened.
///
/// **Three no-ops before anything happens, in widening order of cost:** no board, no vault, and
/// for `PreToolUse` no file. The first is D9's rule (a globally installed hook must not create
/// state for a session that never uses the board); the second is this layer's kill switch, which
/// is the same rule one level in — memory off means silent, not absent.
///
/// Never returns an error to the caller that matters: [`hook_main`] discards it and exits 0.
fn hook_memory(input: &serde_json::Value) -> Result<(), Error> {
    let path = db::db_path()?;
    if !path.exists() {
        return Ok(());
    }
    let Some(vault) = memory::vault_path() else {
        return Ok(());
    };
    let (event, vendor) = hooks::event_and_vendor(input);
    // The payload's id is the fallback for every vendor that exports no session variable —
    // without it this hook exits 0 having delivered nothing, silently (D113).
    let me = identity::resolve_from(hooks::payload_session_id(input))?;
    let conn = db::open_at_for_hook(&path)?;
    let at = db::now()?;

    // Deliberately no `identity::touch` here. Memory is not a participant on the board, and this
    // runs before every file tool call — a roster write per `Read` is amplification for nothing.
    // A failure is disproportionately what is worth remembering, and capturing it needs none of
    // 4a's blocking machinery — it is a hook that reads a payload and writes a file. This is the
    // "worth noting for later" the plan flagged, taken now because it is the cheap half.
    // Compared against the host vendor's spelling rather than Claude's: a Gemini session
    // sends `AfterTool`, and a literal here would make every lane a silent no-op there.
    // Detected from the event when that is unambiguous, because a payload-only vendor exports
    // nothing for `detect` to read and would otherwise be served Claude's vocabulary (D114).
    // The source travels with the injection, because it decides which ledger the notes land in
    // and therefore which number the receipt divides. See `memory::Source`.
    let (injection, source) = match hooks::memory_lane(vendor, event) {
        hooks::MemoryLane::Capture => return capture_failure(&conn, &me, input, at),
        hooks::MemoryLane::File => (
            memory_for_file(&conn, &me, input, at)?,
            memory::Source::File,
        ),
        hooks::MemoryLane::Session => (
            Some(memory_for_session(&conn, &me, &vault, at)?),
            memory::Source::Session,
        ),
    };

    let Some(injection) = injection else {
        return Ok(());
    };
    // The ledger is written by the read path, before the text is emitted. That ordering is the
    // point: recording an injection *is* how injection happens, so it cannot drift into a
    // decorative counter nobody increments (D39).
    memory::record_injected(&conn, &me.id, &injection.shown, at, source)?;
    let mut text = injection.text;
    // Fail-loud, once the count crosses the threshold, through the same channel as everything
    // else. D9's silence is right for delivery; as an unlimited policy for *capture* it is how
    // you come to believe you are recording for months while recording nothing.
    if let Some(notice) = memory::fail_loud_notice(memory::failure_count()) {
        text.push_str("\n\n");
        text.push_str(&notice);
    }
    emit_hook_output(delivery::envelope(event, &text));
    Ok(())
}

/// Record a tool failure as an observation. No model, no blocking, no transcript.
///
/// **Deliberately not 4a.** The plan's self-compression blocks a turn to ask a session to
/// summarise itself, which puts unmeasured LLM-adjacent work inside D9's guarantee. This is the
/// part of 4b needing none of it: the payload already names the tool and the error.
fn capture_failure(
    conn: &rusqlite::Connection,
    me: &identity::Identity,
    input: &serde_json::Value,
    at: f64,
) -> Result<(), Error> {
    let (tool, file) = hooks::tool_and_file(input);
    if memory::should_skip(tool, &memory::skip_tools()) {
        return Ok(());
    }
    let file = file.and_then(|f| claims::relative_to(&me.root, f));
    let detail = hooks::failure_detail(input);
    // Title and cap are `memory::failure_note`'s decision, not this function's.
    let (title, detail) = memory::failure_note(tool, detail);

    memory::observe(
        conn,
        me,
        &memory::Observation {
            // D86. No mind decided this was worth recording — a hook fired on a non-zero exit —
            // so it is searchable and never injected.
            kind: memory::CAPTURE,
            title: &title,
            learned: &detail,
            project: &me.project,
            files: &file.map(|f| vec![f]).unwrap_or_default(),
            cites: &[],
            supersedes: None,
            // A captured failure is an observation, never a rule: nothing a session did badly
            // becomes binding on the next one without a person saying so.
            force: memory::ADVICE,
        },
        at,
    )?;
    Ok(())
}

/// The `SessionStart` block, after making sure the index still matches the vault.
///
/// **The re-index is why deleting `board.db` is survivable rather than silently disabling.**
/// `DESIGN.md` and the board's own README both call the database disposable, so a user will
/// eventually delete it; without this, memory would stop working and say nothing.
fn memory_for_session(
    conn: &rusqlite::Connection,
    me: &identity::Identity,
    vault: &std::path::Path,
    at: f64,
) -> Result<memory::Injection, Error> {
    let stats = match memory::sync_dir(
        conn,
        vault,
        memory::OBSERVATION,
        &me.project,
        at,
        Some(memory::AUTO_INDEX_LIMIT),
    ) {
        Ok(s) => s,
        // A vault that is configured but unreadable is an outage, and saying so is the whole
        // difference between this and claude-mem's three silent months.
        Err(e) => return Ok(memory::render_unavailable(vault, &e.to_string())),
    };
    // D45's guard, decided by `memory::index_is_behind` rather than here — it was the shape of
    // claude-mem's `relevance_count`, a field nobody read, and it belongs where it can be tested.
    let behind = memory::index_is_behind(&stats, memory::count_indexed(conn, &me.project)?);
    // Three numbers, because the renderer cannot derive the other two from the first: what to
    // show, how many exist for this project (so the cap can admit what it hid), and how many
    // exist at all.
    // What this repository *is*, from files at its root — a dozen `stat` calls, and the reason a
    // Rust principle reaches a Rust repository without anyone declaring anything (D82).
    let topics = memory::detect(std::path::Path::new(&me.root));
    let notes = memory::recent_for_project(conn, &me.project, &topics, memory::MAX_INJECTED)?;
    // **The same topics feed the count, or the cap admission lies.** D54's defect exactly: when
    // injection grew to include a scope the count did not, the header rendered "2 of 1 note(s)".
    let in_project = memory::count_active(conn, Some(&me.project), &topics)?;
    let in_vault = memory::count_active(conn, None, &topics)?;
    Ok(memory::render_session(
        &notes,
        &me.project,
        in_project,
        in_vault,
        behind,
        at,
    ))
}

/// The `PreToolUse` block: what is known about the file that is about to be opened.
///
/// **The strictest form of scoping an injection to its consumer.** At `SessionStart` the relevant
/// file is a guess; here the agent has just named it.
fn memory_for_file(
    conn: &rusqlite::Connection,
    me: &identity::Identity,
    input: &serde_json::Value,
    at: f64,
) -> Result<Option<memory::Injection>, Error> {
    let (tool, file) = hooks::tool_and_file(input);
    if memory::should_skip(tool, &memory::skip_tools()) {
        return Ok(None);
    }
    let Some(file) = file else {
        return Ok(None);
    };
    // Outside this repository is outside this lookup: `note_paths` holds repo-relative globs, so
    // an absolute path from another tree would match nothing and cost a query to find out.
    let Some(rel) = claims::relative_to(&me.root, file) else {
        return Ok(None);
    };
    let (notes, total) = memory::concerning(conn, &rel)?;
    Ok(memory::render_file(&notes, &me.project, &rel, total, at))
}

fn hook_deliver(mode: &str, input: &serde_json::Value) -> Result<(), Error> {
    // The no-op fast path. A globally installed hook runs in sessions that never touch the
    // board, and it must not create a database for them.
    let path = db::db_path()?;
    if !path.exists() {
        return Ok(());
    }

    let (event, vendor) = hooks::event_and_vendor(input);
    // The payload's id is the fallback for every vendor that exports no session variable —
    // without it this hook exits 0 having delivered nothing, silently (D113).
    let me = identity::resolve_from(hooks::payload_session_id(input))?;
    let mut conn = db::open_at_for_hook(&path)?;
    identity::touch(&conn, &me, None)?;

    // An edit that already happened: record the claim, and — since PostToolUse output *is*
    // injected into the model's context — say so now rather than at the next turn boundary.
    // A session that ends lapses its claims now instead of running out their TTL (D109).
    // Nothing is printed for it: the session is over, so there is no context to inject into, and
    // the platform reads nothing from a SessionEnd hook. Best effort — a crash never fires this,
    // and the TTL remains the backstop.
    let is_start = match hooks::deliver_action(vendor, event) {
        hooks::DeliverAction::RecordEdit => {
            return post_tool_use(&mut conn, &me, input, event, vendor);
        }
        hooks::DeliverAction::LapseClaims => {
            claims::end_session(&conn, &me)?;
            return Ok(());
        }
        hooks::DeliverAction::Offer { start } => start,
    };

    // deliverable(), not inbox(): automatic injection spends context the agent did not ask to
    // spend, so it backs off after MAX_OFFERS. An explicit `amb inbox` still shows everything.
    let unread = messages::deliverable(&conn, &me)?;
    let conflicts = claims::my_conflicts(&conn, &me)?;
    let Some(mut rendered) =
        delivery::render_all(&unread, &conflicts, db::now()?, is_start, &me.project)
    else {
        return Ok(());
    };

    // **The reader's own policy, honoured on the one channel that bypasses it** (D149). Claude
    // Code grew a cross-session inbox with an `accept`/`hold`/`refuse` control, and `amb` is a
    // second route into the same context that never consulted it — so a reader who set `refuse`
    // still received peer mail. Read here rather than at the top of the hook because it costs
    // four `stat`s and this is the first line that knows there is anything to deliver.
    let home = std::env::var("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let cwd = std::env::current_dir().unwrap_or_default();
    let policy = hooks::effective_inbound_policy(vendor, &home, &cwd);
    if !policy.delivers() {
        // **Nothing is marked delivered, because nothing was delivered.** `emit` records the
        // offer and the back-off counts it (D23); charging a message an offer the reader was
        // never shown would retire it unread, which is the silence this project keeps finding.
        //
        // `Hold` still spends one line, `Refuse` spends none. The host's own wording for hold is
        // "shown to your user in the transcript, not delivered to you", and `amb` cannot do that
        // — the model's context is its only channel to a session, so there is no surface that
        // reaches the user past the agent. One line is the closest honest rendering, and a
        // silent hold would be exactly what D130 refused. Under `Refuse` the reader has asked for
        // silence explicitly, so `amb doctor` carries the report instead.
        if policy == hooks::InboundPolicy::Hold {
            emit_hook_output(delivery::envelope(
                event,
                &delivery::held_notice(rendered.shown.len()),
            ));
        }
        return Ok(());
    }

    if is_start && mode == "monitor" {
        rendered.text.push_str(
            "\n\nFor immediate delivery, run `amb watch --timeout 300 --json` under your \
             Monitor tool; it blocks until mail arrives.",
        );
    }

    emit(&mut conn, &me, event, messages::Lane::Sweep, &rendered)
}

/// Inject a block of context, recording that the mail in it was offered.
///
/// The two delivery paths differ in *what* they select and *how* they render it; they agree
/// exactly here, and this is where D9's "record the offer, never a read" lives on the hook side.
/// Keeping it in one place is the point — when it was written out at both call sites, the two
/// copies had to be kept in step by hand.
///
/// **That agreement was also why nothing could tell the two apart, so the lane is now an
/// argument** (D143 split the paths; the ledger did not follow). It is passed rather than derived
/// from `event` because `event` carries the *vendor's* spelling — `envelope` needs it to name the
/// hook back to the runtime — and a lane named `AfterTool` on a Gemini board would be invisible
/// to a `doctor` looking for `PostToolUse`. `messages::Lane` names the selector instead.
fn emit(
    conn: &mut rusqlite::Connection,
    me: &identity::Identity,
    event: &str,
    lane: messages::Lane,
    rendered: &delivery::Rendered,
) -> Result<(), Error> {
    messages::mark_delivered_all(conn, me, &rendered.shown, lane)?;
    // The same discipline for conflicts, against the set that was rendered rather than the set
    // that was selected (D33, D44). Without this the Stop sweep re-injects an identical warning
    // at every turn boundary until a four-hour lease runs out, for a session that has ended.
    claims::record_notices(conn, me, &rendered.conflicts_shown)?;
    emit_hook_output(delivery::envelope(event, &rendered.text));
    Ok(())
}

/// Handle the tool-completed hook — Claude's `PostToolUse`, Gemini's `AfterTool`: record the
/// edit, then deliver what is genuinely new.
///
/// **Mid-turn delivery, and it is the cheapest large improvement available here.** `SessionStart`
/// and `Stop` deliver at a session's start and at turn boundaries; an agent grinding through a
/// forty-minute autonomous turn received nothing in between. This hook fires after every tool
/// call, so it closes that gap with no daemon and no polling — using a hook `amb` already
/// installs and whose output it used to discard.
///
/// It was discarded on the belief that `PostToolUse` output is not injected into a model's
/// context. **Verified 2026-08-27, first-hand, on this machine:** a probe hook emitting
/// `hookSpecificOutput.additionalContext` on `PostToolUse` had its exact text appear in the
/// reading session's context. That is the same class of correction `MEASUREMENTS.md` M4 records —
/// a documentation summary standing in for an observation — so it was tested rather than trusted
/// a second time (D25).
///
/// **What keeps it from becoming noise** is that both halves are restricted to *new* facts:
/// mail that has never been offered, and a conflict only on an edit that took a claim rather
/// than renewing one. Re-editing the same contested file is silent; `Stop` remains the sweep.
///
/// **`event` is passed rather than spelled, and that is the whole of the fix it carries.** Three
/// of the four `delivery::envelope` call sites already forwarded the name the payload announced;
/// this one wrote `"PostToolUse"`, so a Gemini session's `AfterTool` hook emitted an envelope
/// naming an event Gemini does not have. The guard that should have caught it says so in its own
/// message — `claims_e2e`'s *"the envelope must name the event that fired"* — and could not,
/// because under Claude the constant and the payload are the same string. M17's shape: the
/// fixture never reaches the case that separates the rule from a coincidence.
fn post_tool_use(
    conn: &mut rusqlite::Connection,
    me: &identity::Identity,
    input: &serde_json::Value,
    event: &str,
    vendor: &amb::vendors::Vendor,
) -> Result<(), Error> {
    let conflicts = observe_edit(conn, me, input, vendor)?;
    let unread = messages::undelivered(conn, me)?;
    let Some(rendered) = delivery::render_all(&unread, &conflicts, db::now()?, false, &me.project)
    else {
        return Ok(());
    };
    emit(conn, me, event, messages::Lane::Urgent, &rendered)
}

/// Record a claim from an edit the agent just performed, and report what it collided with.
///
/// The rule for *whether* this is a claim, and under what path, lives in
/// [`amb::claims::edited_path`]; all this does is perform the write.
///
/// Returns conflicts **only when the claim was newly taken**. Renewing a claim on a file this
/// agent has already been warned about says nothing new, and repeating it after every edit is
/// how an advisory system trains agents to ignore it (D19).
fn observe_edit(
    conn: &rusqlite::Connection,
    me: &identity::Identity,
    input: &serde_json::Value,
    vendor: &amb::vendors::Vendor,
) -> Result<Vec<claims::Claim>, Error> {
    let (tool, file) = hooks::tool_and_file(input);
    let Some(rel) = claims::edited_path(vendor.edit_tools, &me.root, tool, file) else {
        return Ok(Vec::new());
    };
    let taken = claims::take(conn, me, &rel, None, None, claims::Source::Observed)?;
    // D19's rule is `claims::conflicts_to_report`, not an `if` here.
    Ok(claims::conflicts_to_report(&taken))
}

/// Append each `--attach`ed file's provenance block to a body (D142).
///
/// Glue in the shell, beside [`read_body`]: the hashing and rendering are the library's
/// (`amb::attach`), and this only reads the named files and joins the block on. An unreadable path
/// propagates as an error, so an attachment that cannot be honoured stops the send rather than
/// vanishing from it.
fn with_attachments(mut body: String, attach: &[String]) -> Result<String, Error> {
    if !attach.is_empty() {
        let attachments = attach
            .iter()
            .map(|p| amb::attach::read(p))
            .collect::<Result<Vec<_>, _>>()?;
        body.push_str(&amb::attach::render_block(&attachments));
    }
    Ok(body)
}

/// Resolve a message body from `--body`, or from a file or stdin via `--body-file`.
///
/// `clap` already enforces that one of the two is present; the final arm is the honest way to
/// say so without an `unwrap` in a binary other agents invoke from hooks.
fn read_body(body: Option<&str>, body_file: Option<&str>) -> Result<String, Error> {
    match (body, body_file) {
        (Some(b), _) => Ok(b.to_string()),
        (None, Some("-")) => {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|source| {
                Error::Io {
                    context: "reading the body from stdin".into(),
                    source,
                }
            })?;
            Ok(s)
        }
        (None, Some(path)) => {
            // Refuse a file that cannot possibly hold a legal body *before* allocating it. A
            // character is at most four bytes in UTF-8, so anything past `4 × MAX_BODY` bytes is
            // over the cap whatever it contains — the only refusal a byte count can soundly
            // support, and enough to stop a mistyped path at a multi-gigabyte file from being
            // read into memory to be rejected. Everything smaller is read and counted exactly by
            // `messages::send`, unchanged.
            //
            // `metadata` rather than `File::metadata` after opening: one syscall, and a path that
            // will not stat is a path that will not read, so the error is the same either way.
            let io = |source| Error::Io {
                context: format!("reading the body from {path}"),
                source,
            };
            let max_bytes = 4 * messages::MAX_BODY as u64;
            let bytes = std::fs::metadata(path).map_err(io)?.len();
            if bytes > max_bytes {
                return Err(Error::BodyFileTooLarge {
                    path: path.to_string(),
                    bytes,
                    max: messages::MAX_BODY,
                    max_bytes,
                });
            }
            std::fs::read_to_string(path).map_err(io)
        }
        (None, None) => Err(Error::MissingBody),
    }
}

/// Print a JSON value, falling back to a valid JSON error object rather than panicking.
///
/// A hook feeds this straight into a model's context, so emitting malformed JSON is worse than
/// emitting an error — the reader cannot tell the difference between a bug and an empty inbox.
///
/// **The version goes on here rather than at 31 call sites**, which is the only reason it is
/// cheap: every `--json` path in this file already funnels through this function. The hook
/// envelope deliberately does *not* get one — `delivery::envelope` emits the host CLI's own hook
/// schema, and adding a field to somebody else's format is the mistake D111 was written about.
fn print_json(v: &serde_json::Value) {
    let stamped;
    let v = match v {
        serde_json::Value::Object(map) => {
            let mut m = map.clone();
            m.insert("v".into(), JSON_CONTRACT.into());
            stamped = serde_json::Value::Object(m);
            &stamped
        }
        // Not an object, so there is nowhere to put it. No command emits this today; printing it
        // unstamped is better than wrapping and changing the shape of output nobody asked about.
        other => other,
    };
    match serde_json::to_string(v) {
        Ok(s) => println!("{s}"),
        Err(e) => println!(r#"{{"error":"could not serialise output: {e}"}}"#),
    }
}

/// The `amb memory` arm.
///
/// Split out rather than inlined into [`run`]'s match because it is a subcommand tree of its own,
/// and because the kill switch reads better as one function that either has a vault or does not.
/// Like the rest of this file it holds no logic — every decision is in `amb::memory`.
fn run_memory(
    cli: &Cli,
    conn: &rusqlite::Connection,
    me: &identity::Identity,
    what: &MemoryCommand,
) -> Result<(), Error> {
    let at = db::now()?;
    match what {
        MemoryCommand::Observe {
            title,
            learned,
            files,
            cites,
            supersedes,
            same_as,
            project,
            force,
        } => {
            let project = project.as_deref().unwrap_or(&me.project);
            let derived = match same_as {
                Some(slug) => Some(memory::derive(conn, me, slug, title, files, learned, at)?),
                None => None,
            };
            let written = memory::observe(
                conn,
                me,
                &memory::Observation {
                    kind: memory::OBSERVATION,
                    title,
                    learned,
                    project,
                    files,
                    cites,
                    supersedes: supersedes.as_deref(),
                    force,
                },
                at,
            )?;
            if cli.json {
                print_json(&written.to_json());
            } else {
                // Queried only on the path that shows them: `near_candidates` records an
                // injection, and the JSON surface never displays these, so bumping the ledger
                // there would charge the layer for something nobody was shown.
                let near = memory::near_candidates(conn, me, files, at)?;
                print!(
                    "{}",
                    memory::render_written(&written, derived.as_ref(), &near)
                );
            }
        }

        MemoryCommand::Cite { ids } => {
            // **`AMB_VAULT` unset means the layer is off, and off has to mean off** (D35). Without
            // this the command exits 0 and records a citation, because the *index* still holds the
            // note rows the vault no longer backs — so `resolve` succeeds and the ledger grows on
            // a layer nobody enabled. Every other memory write exits 78 here, and the two states
            // this conflates are the two devt's bridge maps to different reasons: 78 is
            // `memory_disabled` and a hard stop, 65 is "that note is missing". Found by running
            // the command with the vault unset, which no test would have covered.
            let _ = memory::require_vault()?;
            // Resolved before anything is recorded, on `observe`'s rule: an unknown id must not
            // leave a half-written ledger. `resolve` is the same function `--cites` uses, so the
            // two spellings of "which note is this" cannot diverge.
            let resolved = ids
                .iter()
                .map(|i| memory::resolve(conn, i))
                .collect::<Result<Vec<_>, Error>>()?;
            let recorded = memory::record_cited(conn, &me.id, &resolved, at)?;
            let cited = memory::Cited {
                ids: resolved.iter().map(memory::NoteId::display).collect(),
                recorded,
            };
            if cli.json {
                print_json(&cited.to_json());
            } else {
                print!("{}", memory::render_cited(&cited));
            }
        }

        MemoryCommand::Recall {
            query,
            file,
            across_repos,
            origin,
            project,
            all_projects,
            limit,
        } => {
            // **D35's kill switch was enforced by an implementation need, not by a policy gate,
            // and so it had a hole exactly where nothing needed the vault.** `memory::search` calls
            // `require_vault` because *matching* has to read note files — a query cannot be
            // answered without them. A query-less `recall` is a browse: it returns the newest rows
            // straight from the index, needs no file, and therefore never reached that call. So
            // with `AMB_VAULT` unset — memory off — `amb memory recall --json` answered with
            // titles, excerpts, files and vault paths, exited 0, and recorded a `searches` row on
            // a layer nobody enabled.
            //
            // D51's shape, one level up: the guard was correct by accident, because an unrelated
            // requirement happened to need the same resource. The fix is the guard the policy
            // actually wants, stated once, before anything is read or recorded.
            //
            // Found through devt: its bridge probes availability with exactly that query-less
            // recall, so `status()` could never report `memory_disabled` and the health check
            // written to consume it would have been dead for its main case.
            memory::require_vault()?;
            let lane = memory::search_lane(file.is_some(), *across_repos);
            let notes = match file {
                // A path lookup deliberately ignores --project: "who touched this file, in any
                // repo on this machine" is the one question no per-repo tool can answer.
                // The total is discarded here: a human at a terminal is not being injected
                // into, so there is nothing to cap and nothing to admit hiding.
                Some(f) if *across_repos => {
                    // Counted, because "is the differentiator ever used?" is the plan's receipt
                    // for 4b and a feature nobody runs looks identical to one quietly working.
                    db::bump(conn, memory::COUNTER_CROSS_REPO, at);
                    memory::across_repos(conn, f, &me.project)?
                }
                Some(f) => memory::concerning(conn, f)?.0,
                None => {
                    let scope = if *all_projects {
                        None
                    } else {
                        Some(project.as_deref().unwrap_or(&me.project))
                    };
                    memory::search(conn, query.as_deref(), scope, *limit as usize)?
                }
            };
            // Recorded whatever the answer was, and *before* it is rendered: a search that
            // found nothing is the reading D89 exists to make possible, so it is the one that
            // must not be skipped.
            memory::record_search(
                conn,
                &memory::Search {
                    session: &me.id,
                    lane,
                    origin,
                    query: query.as_deref(),
                },
                &notes,
                &me.project,
                at,
            )?;
            if cli.json {
                let items: Vec<_> = notes.iter().map(|n| n.to_json(at)).collect();
                print_json(&serde_json::json!({ "count": items.len(), "notes": items }));
            } else {
                // Only computed on a miss, and only when a scope was applied: it is a second
                // query, and the reader has already stopped. `file` lookups deliberately ignore
                // `--project` (they ask "who touched this, in any repo"), so they are already
                // unscoped and there is nowhere else to look.
                let elsewhere = match (notes.is_empty(), file.is_none() && !*all_projects) {
                    (true, true) => {
                        let scope = project.as_deref().unwrap_or(&me.project);
                        let wider = memory::search(conn, query.as_deref(), None, *limit as usize)?;
                        memory::Elsewhere::Beyond {
                            project: scope.to_string(),
                            matching: wider.len(),
                        }
                    }
                    _ => memory::Elsewhere::Everywhere,
                };
                print!("{}", memory::render_recall(&notes, at, &elsewhere));
            }
        }

        MemoryCommand::Derive {
            slug,
            title,
            note,
            files,
        } => {
            if !memory::promotion_enabled() {
                return Err(Error::BadArgument {
                    flag: "AMB_MEMORY_PROMOTION",
                    input: "unset".into(),
                    reason: "the promotion pipeline is switched off".into(),
                });
            }
            let d = memory::derive(conn, me, slug, title, files, note, at)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "id": d.id.display(),
                    "created": d.created,
                    "independent": d.independent,
                    "derived_count": d.count,
                    "derived_in": d.projects,
                    "ready": d.count >= memory::PROMOTION_THRESHOLD,
                    "path": d.path.display().to_string(),
                }));
            } else {
                print!("{}", memory::render_derived(&d));
            }
        }

        MemoryCommand::Candidates { ready } => {
            let vault = memory::require_vault()?;
            let notes = memory::list_candidates(conn, &vault, at, *ready)?;
            if cli.json {
                let items: Vec<_> = notes
                    .iter()
                    .map(|n| {
                        serde_json::json!({
                            "id": n.id.display(),
                            "title": n.title,
                            "status": n.status,
                            "derived_count": n.derivations.len(),
                            "derived_in": memory::projects_of(n),
                            "ready": n.derivations.len() >= memory::PROMOTION_THRESHOLD,
                            "declined": n.declined_at.is_some(),
                        })
                    })
                    .collect();
                print_json(&serde_json::json!({ "count": items.len(), "candidates": items }));
            } else {
                print!("{}", memory::render_candidates(&notes));
            }
        }

        MemoryCommand::Promote {
            id,
            decline,
            reject,
            phrases,
            yes,
            direct,
            scope,
        } => {
            let vault = memory::require_vault()?;
            let note_id = memory::parse_id(id).ok_or_else(|| Error::NoSuchNote(id.clone()))?;
            if *decline {
                memory::decline(conn, &note_id, at)?;
                if cli.json {
                    print_json(&serde_json::json!({ "declined": note_id.display() }));
                } else {
                    println!(
                        "declined {} — not offered again until it derives",
                        note_id.display()
                    );
                }
                return Ok(());
            }
            if *reject {
                let removed = memory::reject(conn, &note_id, phrases, at)?;
                if cli.json {
                    print_json(&serde_json::json!({
                        "rejected": note_id.display(),
                        "phrases": phrases,
                        "redacted": removed,
                    }));
                } else {
                    println!(
                        "rejected {} — {} phrase(s) will refuse this again",
                        note_id.display(),
                        phrases.len()
                    );
                    // Word-for-word what the other write paths print, because two spellings of
                    // one guarantee is two guarantees to keep in step.
                    if removed > 0 {
                        println!("  {removed} value(s) redacted before writing");
                    }
                }
                return Ok(());
            }
            if *direct {
                if !*yes {
                    if cli.json {
                        print_json(&memory::gate_json("--direct --yes", None));
                    } else {
                        println!("{}", memory::render_direct_gate());
                    }
                    return Ok(());
                }
                let promoted = memory::promote_direct(conn, me, &note_id, at)?;
                if cli.json {
                    print_json(&serde_json::json!({ "promoted": promoted.id.display() }));
                } else {
                    println!("promoted {} directly", promoted.id.display());
                    println!("  no derivation ledger — the file records that it was direct");
                }
                return Ok(());
            }
            let candidate = memory::load(&vault, &note_id, at)?;
            if !*yes {
                // **The offer, and it deliberately costs something to accept.** One candidate,
                // its derivations spelled out rather than counted, and no write until --yes.
                // A batch with a single confirmation is a rubber stamp, and a rubber stamp is
                // D16's defect with extra steps (D49).
                //
                // `--json` too: the primer promises it on any command, and this gate was one of
                // three arms that broke that promise — an agent parsing stdout got prose on
                // exactly the human-gate paths. `written: false` is the load-bearing field; the
                // gate survives the format.
                let routed = memory::destination(&candidate);
                if cli.json {
                    print_json(&memory::gate_json(
                        "--yes",
                        Some(memory::offer_json(&candidate, &routed)),
                    ));
                } else {
                    print!("{}", memory::render_offer(&candidate, &routed));
                }
                return Ok(());
            }
            let chosen = scope
                .as_deref()
                .map(amb::address::parse_scope)
                .transpose()?;
            let promoted = memory::promote(conn, me, &note_id, chosen, at)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "promoted": promoted.id.display(),
                    "from": note_id.display(),
                }));
            } else {
                println!("promoted {} → {}", note_id.display(), promoted.id.display());
                println!("  the candidate is archived, not deleted — it holds the evidence");
            }
        }

        MemoryCommand::Export {
            project,
            repo,
            check,
        } => {
            let vault = memory::require_vault()?;
            let project = project.as_deref().unwrap_or(&me.project);
            let repo = repo.clone().unwrap_or_else(|| me.root.clone());
            let repo = std::path::Path::new(&repo);
            let exports = memory::plan_export(conn, &vault, project, at)?;
            if *check {
                let st = memory::check_export(&exports, repo);
                // Both counted: the plan asks whether `--check` ever *fires*, and answering that
                // needs to know how often it *ran* — never firing over a thousand runs and never
                // firing because it was never run are opposite conclusions.
                db::bump(conn, memory::COUNTER_EXPORT_CHECK, at);
                if st.drifted() {
                    db::bump(conn, memory::COUNTER_EXPORT_STALE, at);
                }
                if cli.json {
                    print_json(&serde_json::json!({
                        "drifted": st.drifted(),
                        "current": st.current,
                        "stale": st.stale,
                        "missing": st.missing,
                    }));
                } else {
                    print!("{}", memory::render_export_check(&st, repo, project));
                }
                if st.drifted() {
                    // Non-zero so CI or a pre-commit hook fails on drift rather than reporting it
                    // into a log nobody reads.
                    return Err(Error::ExportStale {
                        count: st.stale.len() + st.missing.len(),
                        repo: repo.display().to_string(),
                    });
                }
                return Ok(());
            }
            let n = memory::write_export(&exports, repo)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "written": n,
                    "repo": repo.display().to_string(),
                    "files": exports.iter().map(|e| e.rel_path.clone()).collect::<Vec<_>>(),
                }));
            } else {
                println!("wrote {n} decision(s) into {}", repo.display());
                for e in &exports {
                    println!("  {}", e.rel_path);
                }
            }
        }

        MemoryCommand::Capture {
            transcript,
            summary,
        } => {
            let path = transcript
                .clone()
                .or_else(|| std::env::var("CLAUDE_CODE_TRANSCRIPT_PATH").ok())
                .ok_or_else(|| Error::BadArgument {
                    flag: "--transcript",
                    input: "unset".into(),
                    reason: "no transcript path given and CLAUDE_CODE_TRANSCRIPT_PATH is unset"
                        .into(),
                })?;
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let facts = memory::parse_transcript(&text, &me.root);
            if !facts.worth_capturing(summary.as_deref()) {
                // Nothing worth a note. Said out loud rather than writing an empty one, because a
                // vault of contentless notes is how the injection cap starts hiding real ones.
                if cli.json {
                    print_json(&serde_json::json!({ "captured": false, "reason": "no facts" }));
                } else {
                    println!("nothing to capture from {path}");
                }
                return Ok(());
            }
            let written = memory::capture_session(conn, me, &facts, summary.as_deref(), at)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "captured": true,
                    "id": written.id.display(),
                    "files": facts.files,
                    "failures": facts.failures,
                    "tools": facts.tools,
                }));
            } else {
                println!(
                    "captured {} → {}",
                    written.id.display(),
                    written.path.display()
                );
                println!(
                    "  {} tool call(s), {} file(s), {} failure(s)",
                    facts.tools,
                    facts.files.len(),
                    facts.failures.len()
                );
            }
        }

        MemoryCommand::Expire => {
            let vault = memory::require_vault()?;
            let n = memory::expire_candidates(conn, &vault, at)?;
            if cli.json {
                print_json(&serde_json::json!({ "expired": n }));
            } else {
                println!("{n} candidate(s) expired");
            }
        }

        MemoryCommand::History { id } => {
            memory::require_vault()?;
            let note = memory::parse_id(id).ok_or_else(|| Error::NoSuchNote(id.clone()))?;
            let (before, after) = memory::history(conn, &note)?;
            if cli.json {
                let step = |s: &memory::Step| serde_json::json!({"id": s.id, "title": s.title, "status": s.status});
                print_json(&serde_json::json!({
                    "id": note.display(),
                    "replaced": before.iter().map(step).collect::<Vec<_>>(),
                    "replaced_by": after.iter().map(step).collect::<Vec<_>>(),
                }));
            } else {
                print!("{}", memory::render_history(&note, &before, &after));
            }
        }
        MemoryCommand::Index => {
            let vault = memory::require_vault()?;
            let stats = memory::reindex(conn, &vault, at)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "vault": vault.display().to_string(),
                    "scanned": stats.scanned,
                    "indexed": stats.indexed,
                    "unchanged": stats.unchanged,
                    "unreadable": stats.unreadable,
                    "pruned": stats.pruned,
                    "link_problems": memory::validate_links(conn)?
                        .iter()
                        .map(|p| serde_json::json!({
                            "note": p.note, "kind": p.kind, "detail": p.detail
                        }))
                        .collect::<Vec<_>>(),
                    "unknown_keys": memory::unknown_keys(&vault)
                        .iter()
                        .map(|u| serde_json::json!({ "note": u.note, "key": u.key }))
                        .collect::<Vec<_>>(),
                }));
            } else {
                print!(
                    "{}",
                    memory::render_index(
                        &stats,
                        &memory::validate_links(conn)?,
                        &memory::unknown_keys(&vault)
                    )
                );
            }
        }

        MemoryCommand::Coverage { project } => {
            let c = memory::coverage(conn, project.as_deref().unwrap_or(&me.project))?;
            if cli.json {
                print_json(&c.to_json());
            } else {
                print!("{}", memory::render_coverage(&c));
            }
        }

        MemoryCommand::Status { days, all_time } => {
            // **The open window is the default, and that is the whole point of D87.** `--days`
            // slides with `now` and can only express whole days, so it could never name the
            // instant D79 defined; leaving it as the only control meant the printed ratio was
            // computed over events the decision had excluded, including a hand-run probe.
            // The precedence is `memory::counting_window`'s, not this arm's — D78's rule, applied
            // when the decision was written rather than after it had drifted here untested.
            let open = memory::window_start(conn, memory::INJECTION_WINDOW)?;
            let (since, corpus) = memory::counting_window(*days, *all_time, open, at);
            let st = memory::status(conn, since)?;
            // Read, never assumed. An unreadable or absent settings file is `Unknown`, never
            // `Incomplete` — see `hooks::HookState`. Every decision about what this means lives in
            // the library; this arm reads a file and prints what it is given.
            // The host vendor, not Claude Code. This state feeds `Receipt::verdict`, which is the
            // instrument D59's withdrawal is read off — so reading the wrong CLI's settings file
            // is not a cosmetic slip but D91's shape exactly: a verdict computed from an event
            // that did not happen here.
            let vendor = amb::vendors::detect();
            let hook_state =
                match hooks::settings_path(vendor).and_then(|p| hooks::read_settings(&p)) {
                    Ok(settings) => hooks::memory_state(&settings, vendor),
                    Err(_) => hooks::HookState::Unknown,
                };
            if cli.json {
                print_json(&st.to_json(&hook_state));
                return Ok(());
            }
            // **Every line of this used to be here** — 190 of them, in the one file with no
            // tests, printing the instrument D59 retires a feature on (D92).
            println!(
                "{}",
                memory::render_status(&st, &corpus, &hook_state, memory::failure_count())
            );
        }

        MemoryCommand::Window { open, reopen } => {
            // **Reporting is the default and opening is the flag**, because a window is opened
            // once and read many times, and the destructive spelling should never be the one you
            // get by typing the noun.
            if !open && !reopen {
                // Read only on the path that uses it — `window_open` does its own lookup, so
                // fetching here unconditionally queried the row twice and discarded one.
                let since = memory::window_start(conn, memory::INJECTION_WINDOW)?;
                if cli.json {
                    print_json(&memory::window_report_json(since));
                } else {
                    print!("{}", memory::render_window_report(since, at));
                }
                return Ok(());
            }
            let change = memory::window_open(conn, memory::INJECTION_WINDOW, at, *reopen)?;
            if cli.json {
                print_json(&change.to_json());
            } else {
                print!("{}", memory::render_window_change(&change, at));
            }
        }
    }
    Ok(())
}

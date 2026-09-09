//! Typed domain errors.
//!
//! `thiserror` here rather than `anyhow`, because these are the failures a *caller* may want to
//! match on — a hook deciding whether a non-zero exit means "misconfigured" or "try again".
//!
//! **`main.rs` does not use `anyhow` either, and this paragraph said it did** (M68). The claim
//! was that `anyhow` lived at the binary boundary "where the only remaining job is to print and
//! pick an exit code". Nothing there ever imported it: `main` matches on this enum directly and
//! maps it through `Error::exit_code`, which is the stronger design and the one D97 depends on.
//! The dependency was declared, compiled into every build, and read by no line of code.
//!
//! Kept as a note rather than deleted because of what it cost to find. A false comment about a
//! mechanism sends the next reader looking for a crate that is not there — the failure `sync_dir`
//! and `recall` are both recorded for — and here it was **load-bearing in the wrong direction**:
//! it made an unused dependency look deliberate. `cargo` cannot warn about this, and
//! `find_unread_fields.py` looks at fields; `tools/check_unused_deps.py` now does the arithmetic.

/// Everything this library can fail with.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// **Named per vendor rather than per CLI, because this message reaches a person on the one
    /// path where `amb` knows least about them** (D111). It said *"run inside a Claude Code
    /// session where CLAUDE_CODE_SESSION_ID is set"* for as long as Claude Code was the only
    /// vendor, and stayed that way after Gemini shipped — so a Gemini session with no id was told
    /// to go and be a different CLI. The list is static, and
    /// `the_identity_error_names_every_shipped_vendors_session_variable` reddens if a vendor is
    /// added to `VENDORS` without a line here. A *manifest* vendor cannot be listed at compile
    /// time, which is why the sentence ends at `amb doctor` — the one command that enumerates
    /// them at runtime, and the one that now runs without an identity at all (D73).
    #[error(
        "no agent identity: set AMB_AGENT, or run inside an agent CLI that exports a session id \
         \u{2014} Claude Code sets CLAUDE_CODE_SESSION_ID, Gemini CLI sets GEMINI_SESSION_ID. \
         `amb doctor` lists every vendor this build knows, including any you added."
    )]
    NoIdentity,

    #[error(
        "refusing to open {path}: it is inside a synced volume ({marker}), where SQLite's file \
         locking is not reliably honoured. Set AMB_DB to a local path."
    )]
    SyncedVolume { path: String, marker: String },

    #[error(
        "refusing to open {path}: it is on a {fstype} volume, and SQLite in WAL mode requires \
         every process using a database to be on the same host — \"processes on separate host \
         machines obviously cannot share memory with each other\". Set AMB_DB to a local path."
    )]
    RemoteVolume { path: String, fstype: String },

    #[error("invalid address {input:?}: {reason}")]
    BadAddress { input: String, reason: String },

    /// An argument that is not an address, refused for a reason of its own.
    ///
    /// **[`Error::BadAddress`] was carrying four of these and the message was a lie in every
    /// one.** `amb --json install --vendor nope` answered
    /// `{"kind":"bad_address","message":"invalid address \"nope\": unknown vendor…"}` — a vendor
    /// is not an address, and an agent branching on `kind` was told to look at its recipient. The
    /// same sentence covered a bad `--mode`, an empty claim path and a missing `--transcript`.
    ///
    /// Naming the flag rather than folding it into the reason is what makes the message usable
    /// without the command that produced it, which is the position a `--json` consumer reads it
    /// from.
    ///
    /// Exit 64 (`USAGE`), the same as the variant it was split out of, so no caller's exit-code
    /// branch changes. Only the `kind` and the wording become true.
    #[error("invalid value {input:?} for {flag}: {reason}")]
    BadArgument {
        flag: &'static str,
        input: String,
        reason: String,
    },

    #[error("no message with id {0}")]
    NoSuchMessage(i64),

    /// **Retraction is authorial, and this is the board's only sender-scoped write permission**
    /// (D140). Superseding withholds a message from delivery, so allowing it on someone else's
    /// mail would be the first blocking mechanism on a board whose central decision is that
    /// nothing blocks (D5). Distinct from [`Error::NoSuchMessage`] so a caller can tell a
    /// mistyped id from one that is simply not theirs.
    #[error("#{id} was sent by another agent — you can only supersede your own messages")]
    NotYourMessage { id: i64 },

    #[error("no agent named {name:?} is registered in project {project:?}")]
    NoSuchAgent { name: String, project: String },

    /// The name exists — one project over. Carrying the address is the whole point of the
    /// variant: the refusal that withheld it was the only hard failure in a heavy session's
    /// field report (U8).
    #[error(
        "no agent named {name:?} is registered in project {project:?} — did you mean          {name}@{elsewhere}?"
    )]
    AgentInAnotherProject {
        name: String,
        project: String,
        elsewhere: String,
    },

    #[error("the name {name:?} is already taken in project {project:?} — choose another")]
    NameTaken { name: String, project: String },

    /// **The board is newer than this binary, which means this copy of `amb` is stale** (D73, D94).
    /// Constructed from exactly one place — [`crate::db::check_not_newer`], guarded by
    /// `found > expected` — so this is its only meaning, and the remedy is always the binary.
    ///
    /// **Does not say "delete the board", which it used to and which is wrong here** (D141). The
    /// hook-path notice [`crate::delivery::stale_binary_notice`] had already reasoned this out and
    /// routed around the deletion advice; the two had drifted, one carrying the correct fix and one
    /// the looping one (M28). Deleting recreates the board at the old version, a current session
    /// migrates it back up, and the same failure returns — so both surfaces now name the binary.
    #[error(
        "the board at {path} is at schema {found}, newer than this binary's {expected}: this copy \
         of `amb` is stale and refuses to misread it. Reinstall with `tools/install.sh` from the \
         repository (not `cargo install`, which leaves the hook copy stale). The board is fine and \
         nothing is lost."
    )]
    SchemaVersion {
        path: String,
        found: i64,
        expected: i64,
    },

    /// **An uncommitted build refuses to advance the shared board's schema** (D141). A `dirty`
    /// binary's schema corresponds to no commit, so migrating the machine-wide board to it strands
    /// every other session's binary at a version none of them can reproduce — the outage of
    /// 2026-09-07, when a newer-tree build migrated the real board and every installed copy then
    /// refused it. A private board (`AMB_DB` set) is exempt, and `AMB_ALLOW_DIRTY_MIGRATION=1`
    /// overrides deliberately.
    #[error(
        "this build of `amb` is uncommitted (dirty) and will not migrate the shared board at \
         {path} from schema {found} to {expected}: a schema no commit reproduces would strand \
         every other session. Commit the change and reinstall with `tools/install.sh`, or set \
         AMB_ALLOW_DIRTY_MIGRATION=1 to migrate a private board anyway."
    )]
    DirtyMigration {
        path: String,
        found: i64,
        expected: i64,
    },

    #[error("this agent holds no claim on {0}")]
    NoSuchClaim(String),

    /// No vault is configured, so there is nowhere to put a note.
    ///
    /// **This is the memory layer's kill switch, and it is deliberately the only one.** `amb` has
    /// no config file; a vault is somewhere the user already keeps notes and points Obsidian at,
    /// so guessing a default would create a directory nobody asked for. Unset means off, and the
    /// hook is silent rather than absent — see `memory::vault_path`.
    #[error(
        "no vault configured: set AMB_VAULT to a directory for your notes, e.g. \
         AMB_VAULT=~/vault"
    )]
    NoVault,

    #[error("no note with id {0:?} — ids look like `project/2026-08-27-some-slug`")]
    NoSuchNote(String),

    /// A repository's exported decisions disagree with the vault.
    ///
    /// **Its own variant rather than a reused one**, because the exit code is a contract a CI job
    /// or a pre-commit hook branches on, and the message is the thing a human reads when the hook
    /// fails. Borrowing `NoSuchNote` produced "no note with id \"1 exported decision(s) are
    /// stale\"", which is worse than no message.
    #[error(
        "{count} exported decision(s) in {repo} disagree with the vault \u{2014} run \
         `amb memory export` to refresh"
    )]
    ExportStale { count: usize, repo: String },

    #[error(
        "the id {slug:?} matches notes in more than one project: {projects} \u{2014} qualify it \
         as `project/{slug}`"
    )]
    AmbiguousNote { slug: String, projects: String },

    /// D11 is structural here rather than a convention a caller is trusted to honour.
    #[error(
        "{path} is inside the repository at {repo}, and `amb` never writes inside one (D11). \
         Choose a path outside every repository \u{2014} a parent directory works."
    )]
    InsideRepository { path: String, repo: String },

    #[error("invalid duration {input:?}: expected a form like 30m, 4h or 2d")]
    BadDuration { input: String },

    #[error(
        "body is {chars} characters and the limit is {max} \u{2014} refused here rather than \
         stored, because the recipient cannot decline it later"
    )]
    BodyTooLarge { chars: usize, max: usize },

    /// A `--body-file` too large to be a legal body, refused on its size before it is read.
    ///
    /// **Separate from [`Error::BodyTooLarge`] because it measures a different thing, and saying
    /// so is the whole point.** That variant reports an exact character count, which is only
    /// knowable once the file is in memory — and reading a multi-gigabyte file to discover it is
    /// a hundred times over the cap is the cost this avoids. A character occupies at most four
    /// bytes in UTF-8, so a file longer than `4 × max` bytes *cannot* be under the cap whatever
    /// it contains; that is a sound refusal, and it is the only one bytes can support. Anything
    /// smaller is read and counted exactly, as before.
    ///
    /// Reporting bytes rather than an estimated character count keeps the number in the message
    /// one the reader can reproduce with `wc -c`. A lower bound presented as an exact count would
    /// be this codebase's most-documented failure — a number that is wrong for the question the
    /// reader is asking of it.
    #[error(
        "{path} is {bytes} bytes, and a body is capped at {max} characters \u{2014} which cannot \
         exceed {max_bytes} bytes in UTF-8, so this file is too large whatever it contains. \
         Refused before reading it. Send it with --attach instead."
    )]
    BodyFileTooLarge {
        path: String,
        bytes: u64,
        max: usize,
        max_bytes: u64,
    },

    /// `subject`, claim `intent`, or a display `name` past its cap — `BodyTooLarge`'s reasoning
    /// at header scale. One variant for the three siblings because the message is the same
    /// sentence with a different noun, and three copies would drift (M28's rule for constants
    /// holds for wordings too).
    #[error(
        "{field} is {chars} characters and the limit is {max} \u{2014} something that long \
         belongs in the body, or in a file the recipient can choose to open"
    )]
    FieldTooLarge {
        field: &'static str,
        chars: usize,
        max: usize,
    },

    /// A *declared* field holding a character that would break the line it is rendered on.
    ///
    /// **The belt, not the braces, and the distinction decides where it may be raised.**
    /// Containment at the renderer is what actually holds the rule — for rows already on the
    /// board, for a row written by an older binary, and for every renderer added later (M23,
    /// D90, D125). Refusal only adds the courtesy of telling somebody who can still choose
    /// another value, which is D18's argument for making a name clash an error rather than a
    /// silent fallback, and D106's for a cap that reaches the sender.
    ///
    /// **So it is raised on declared input only.** An `--name` and an `amb claim` path were typed
    /// by an agent that is still there to retype them. A path the `PostToolUse` hook *observed*
    /// was not: it records what an agent already did, a filename may legally contain a newline on
    /// Unix, and refusing there would drop the claim with nobody watching — this project's
    /// signature failure, and strictly worse than the forgery it would prevent.
    ///
    /// `FieldTooLarge` is about size and reusing it here would lie about why the value was
    /// refused.
    #[error(
        "{field} contains U+{ch:04X}, which would break the line it is rendered on \u{2014} \
         choose a value without control or separator characters"
    )]
    FieldNotRenderable { field: &'static str, ch: u32 },

    /// The board file is unreadable as a database — the one failure where "delete it" is the
    /// documented remedy, so the error says so at the moment it is needed (D15, U9) rather
    /// than in a doc the person in trouble has not read.
    #[error(
        "the board at {path} is not readable as a database. The board is disposable (D15): \
         move the file aside and it is recreated empty on the next command. Notes live in the \
         vault and are unaffected."
    )]
    CorruptBoard { path: String },

    /// A kind is rendered inside the message header's brackets, so it is a tag with a charset,
    /// not free text (D107).
    #[error(
        "invalid kind {input:?}: a kind is a lowercase tag \u{2014} letters, digits, `_` or \
         `-`, at most 20 characters"
    )]
    BadKind { input: String },

    #[error("a message needs a body: pass --body, or --body-file (use - for stdin)")]
    MissingBody,

    /// **A usage error rather than a silent no-op, because the alternative is a status nobody
    /// can act on.** Rejecting is deliberately dearer than declining (D49 requires the reverse
    /// asymmetry for assent), and naming the phrases is the whole of that cost. A rejection with
    /// none suppresses nothing, so accepting it would leave a candidate marked refused-forever
    /// while every re-spelling of the same idea still comes back.
    #[error(
        "a rejection has to name at least one phrase \u{2014} that is what makes it stronger than \
         `--decline`, which refuses this one candidate. Pass --phrases \"...\",\"...\""
    )]
    EmptyRejection,

    #[error("{context}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("database error while {context}")]
    Sqlite {
        context: String,
        #[source]
        source: rusqlite::Error,
    },

    #[error("could not parse {context} as JSON")]
    Json {
        context: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("PRAGMA {pragma} was requested but the database reports {got:?}")]
    PragmaRefused { pragma: String, got: String },

    #[error("the system clock is before the Unix epoch")]
    ClockBeforeEpoch,
}

/// This crate's result type.
pub type Result<T> = std::result::Result<T, Error>;

/// Attach context to an [`std::io::Error`] without a helper trait at every call site.
pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    move |source| Error::Io {
        context: context.into(),
        source,
    }
}

/// Attach context to a [`rusqlite::Error`].
pub(crate) fn sql(context: impl Into<String>) -> impl FnOnce(rusqlite::Error) -> Error {
    move |source| Error::Sqlite {
        context: context.into(),
        source,
    }
}

/// Exit codes, following the `sysexits.h` convention.
///
/// Distinct codes exist so a *hook* can react without parsing stderr: a misconfiguration is
/// worth surfacing to the user once, while a busy database is worth ignoring until next turn.
pub mod exit {
    /// `EX_USAGE` — the caller passed something malformed.
    pub const USAGE: u8 = 64;
    /// `EX_DATAERR` — the request was well-formed but names something that does not exist.
    pub const DATA: u8 = 65;
    /// `EX_UNAVAILABLE` — the board could not be reached or was busy. Transient; retry later.
    pub const UNAVAILABLE: u8 = 69;
    /// `EX_SOFTWARE` — an internal error. A bug.
    pub const SOFTWARE: u8 = 70;
    /// `EX_CANTCREAT` — a file or directory could not be created.
    pub const CANTCREAT: u8 = 73;
    /// `EX_CONFIG` — the environment is wrong: no identity, or a database in a bad place.
    pub const CONFIG: u8 = 78;
}

/// Whether an invocation asked for JSON, read from the raw arguments.
///
/// **The parse-error path has no other way to know.** `--json` is a field on `Cli`, and on that
/// path `Cli::try_parse` has already failed — there is no struct left to ask. Reading the raw
/// arguments is not a shortcut around clap; it is what remains once clap has declined to produce
/// an answer at all.
///
/// Matches a whole argument, and stops at a bare `--`, so a `--json` that is a *value* does not
/// count — `amb inbox -- --json` searches for that literal string and is not a request for JSON.
/// That is not airtight, and the residual is worth stating rather than implying: without the
/// grammar clap just refused to apply, an argument spelled exactly `--json` before any `--` is
/// indistinguishable from the flag. The failure is bounded and one-directional — at worst a person
/// who typed that literal as its own argument gets a JSON error instead of prose, on an invocation
/// that was already malformed. What shipped before was silence for every machine caller, on the
/// commonest error the tool has.
pub fn json_requested<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    for arg in args {
        match arg.as_ref() {
            "--" => return false,
            "--json" => return true,
            _ => {}
        }
    }
    false
}

impl Error {
    /// A stable machine-readable slug, for `--json` output.
    ///
    /// A caller that asked for JSON gets JSON on the failure path too. Before this it got prose
    /// on stderr and an empty stdout, so an agent parsing output saw nothing at all and had to
    /// fall back to reading English — which is the one thing `--json` exists to avoid.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::NoIdentity => "no_identity",
            Error::SyncedVolume { .. } => "synced_volume",
            Error::RemoteVolume { .. } => "remote_volume",
            Error::BadAddress { .. } => "bad_address",
            Error::BadArgument { .. } => "bad_argument",
            Error::NoSuchMessage(_) => "no_such_message",
            Error::DirtyMigration { .. } => "dirty_migration",
            Error::NotYourMessage { .. } => "not_your_message",
            Error::NoSuchAgent { .. } => "no_such_agent",
            Error::AgentInAnotherProject { .. } => "no_such_agent",
            Error::NameTaken { .. } => "name_taken",
            Error::SchemaVersion { .. } => "schema_version",
            Error::NoSuchClaim(_) => "no_such_claim",
            Error::NoVault => "no_vault",
            Error::NoSuchNote(_) => "no_such_note",
            Error::ExportStale { .. } => "export_stale",
            Error::AmbiguousNote { .. } => "ambiguous_note",
            Error::InsideRepository { .. } => "inside_repository",
            Error::BadDuration { .. } => "bad_duration",
            Error::BodyTooLarge { .. } => "body_too_large",
            Error::BodyFileTooLarge { .. } => "body_file_too_large",
            Error::FieldTooLarge { .. } => "field_too_large",
            Error::FieldNotRenderable { .. } => "field_not_renderable",
            Error::BadKind { .. } => "bad_kind",
            Error::CorruptBoard { .. } => "corrupt_board",
            Error::MissingBody => "missing_body",
            Error::EmptyRejection => "empty_rejection",
            Error::Io { .. } => "io",
            Error::Sqlite { .. } => "database",
            Error::Json { .. } => "json",
            Error::PragmaRefused { .. } => "pragma_refused",
            Error::ClockBeforeEpoch => "clock",
        }
    }

    /// The chain of `source` messages beneath this error, outermost first.
    pub fn causes(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut src = std::error::Error::source(self);
        while let Some(s) = src {
            out.push(s.to_string());
            src = std::error::Error::source(s);
        }
        out
    }

    /// Map an error to the process exit code it should produce.
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::NoIdentity
            | Error::SyncedVolume { .. }
            | Error::RemoteVolume { .. }
            | Error::NoVault => exit::CONFIG,
            Error::BadAddress { .. }
            | Error::BadDuration { .. }
            | Error::BodyTooLarge { .. }
            | Error::FieldTooLarge { .. }
            | Error::FieldNotRenderable { .. }
            | Error::BodyFileTooLarge { .. }
            | Error::BadArgument { .. }
            | Error::BadKind { .. }
            | Error::MissingBody
            | Error::NotYourMessage { .. }
            | Error::EmptyRejection => exit::USAGE,
            Error::NoSuchMessage(_)
            | Error::NoSuchClaim(_)
            | Error::NoSuchAgent { .. }
            | Error::AgentInAnotherProject { .. }
            | Error::NoSuchNote(_)
            | Error::ExportStale { .. } => exit::DATA,
            Error::AmbiguousNote { .. } | Error::InsideRepository { .. } => exit::USAGE,
            Error::NameTaken { .. } => exit::USAGE,
            Error::SchemaVersion { .. } | Error::DirtyMigration { .. } => exit::CONFIG,
            Error::Sqlite { .. } | Error::CorruptBoard { .. } => exit::UNAVAILABLE,
            Error::Io { .. } => exit::CANTCREAT,
            Error::Json { .. } | Error::ClockBeforeEpoch => exit::SOFTWARE,
            Error::PragmaRefused { .. } => exit::UNAVAILABLE,
        }
    }
}

#[cfg(test)]
mod tests {
    /// The identity error names **every shipped vendor's** session variable, enumerated rather
    /// than spot-checked: a vendor added to `VENDORS` without a line in the message goes red here.
    ///
    /// `AMB_AGENT` is asserted first and on purpose. Every other assertion in this test is
    /// satisfied by a message that rendered *something*, so without one needle that must be
    /// present the test would still pass against a message which had lost its vendor half — the
    /// absence-only trap this project keeps finding in its own guards.
    #[test]
    fn the_identity_error_names_every_shipped_vendors_session_variable() {
        let msg = crate::error::Error::NoIdentity.to_string();
        assert!(
            msg.contains("AMB_AGENT"),
            "the override belongs in the message: {msg}"
        );
        for v in crate::vendors::VENDORS {
            for k in v.session_env {
                assert!(
                    msg.contains(k),
                    "{} exports {k} and the error does not name it: {msg}",
                    v.label
                );
            }
        }
    }

    /// `causes` walks the real source chain — the constant-replacement mutants returned an
    /// empty or fabricated chain and nothing noticed, because the binary prints these lines
    /// ("  caused by: …") and no test read them (M55).
    #[test]
    fn the_cause_chain_carries_the_inner_error_outermost_first() {
        let inner = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "inner-detail");
        let err = crate::error::io("opening the board".to_string())(inner);
        let causes = err.causes();
        assert_eq!(causes.len(), 1, "one wrapped source, one cause");
        assert!(causes[0].contains("inner-detail"), "{causes:?}");
    }
}

#[cfg(test)]
mod json_requested_tests {
    use super::json_requested;

    /// A truth table rather than a needle list: every row carries its own expectation, so the
    /// `false` rows cannot pass vacuously the way an absence-only assertion can (M27).
    #[test]
    fn only_a_whole_json_argument_before_any_separator_counts() {
        let cases: &[(&[&str], bool, &str)] = &[
            (&["inbox", "--json"], true, "the flag itself"),
            (&["--json", "inbox"], true, "order does not matter"),
            (&["inbox"], false, "absent"),
            (&[], false, "no arguments at all"),
            (
                &["inbox", "--json-lines"],
                false,
                "a longer flag that merely starts the same",
            ),
            (&["inbox", "json"], false, "the word without the dashes"),
            (
                &["inbox", "--", "--json"],
                false,
                "after `--` it is a value, not a flag",
            ),
            (
                &["inbox", "--json", "--", "x"],
                true,
                "before `--` it is still the flag",
            ),
        ];
        for (args, want, why) in cases {
            assert_eq!(json_requested(*args), *want, "{why}: {args:?}");
        }
    }
}

//! The hook must never break a session.
//!
//! It is installed globally, so it runs in every Claude Code session on the machine — including
//! sessions in projects that have never heard of this tool. D9 makes that a hard requirement:
//! "mail delivery must never break a session." These tests assert it against the real binary,
//! under the conditions that would break a careless implementation.

mod common;
use common::Board;

const START: &str = r#"{"hook_event_name":"SessionStart"}"#;
const STOP: &str = r#"{"hook_event_name":"Stop"}"#;

/// The context a hook injected, or `None` when it stayed silent.
fn injected(out: &str) -> Option<String> {
    if out.trim().is_empty() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("hook emits valid JSON");
    Some(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("context")
            .to_string(),
    )
}

#[test]
fn with_no_board_the_hook_says_nothing_and_creates_nothing() {
    // The property that makes a global install safe for people who never use amb.
    let b = Board::new();
    let (code, out) = b.hook("uuid-a", "turn", START);

    assert_eq!(code, 0, "a hook must always succeed");
    assert!(
        out.is_empty(),
        "and emit nothing when there is no board, got {out:?}"
    );
    assert!(
        !std::path::Path::new(&b.db).exists(),
        "it must not create a database for a session that never uses one"
    );
}

#[test]
fn with_mail_waiting_the_hook_emits_a_valid_envelope() {
    let b = Board::new();
    b.run("uuid-alice", &["register", "--name", "alice"]);
    b.run("uuid-bob", &["register", "--name", "bob"]);
    b.run(
        "uuid-alice",
        &[
            "send",
            "bob",
            "--subject",
            "wake up",
            "--body",
            "there is work",
        ],
    );

    let (code, out) = b.hook("uuid-bob", "turn", START);
    assert_eq!(code, 0);

    let ctx = injected(&out).expect("mail must be injected");
    assert!(
        ctx.contains("wake up"),
        "the message must be in the injected context"
    );
    assert!(
        ctx.contains("from \"alice\""),
        "and attributed by name, quoted — the name is the sender's to choose"
    );
    assert!(
        ctx.contains("amb reply"),
        "SessionStart must also teach the command surface"
    );
}

#[test]
fn a_stop_event_delivers_without_repeating_the_primer() {
    let b = Board::new();
    b.run("uuid-alice", &["register", "--name", "alice"]);
    b.run("uuid-bob", &["register", "--name", "bob"]);
    b.run(
        "uuid-alice",
        &["send", "bob", "--subject", "later", "--body", "b"],
    );

    let (code, out) = b.hook("uuid-bob", "turn", STOP);
    assert_eq!(code, 0);

    let ctx = injected(&out).expect("mail must be injected");
    assert!(ctx.contains("later"), "the message is delivered");
    assert!(
        !ctx.contains("You are on the agent messageboard"),
        "but the primer is not repeated"
    );
}

#[test]
fn an_empty_inbox_emits_nothing_on_stop() {
    // Silence is the common case at a turn boundary; it must cost nothing and add no context.
    let b = Board::new();
    b.run("uuid-bob", &["register", "--name", "bob"]);

    let (code, out) = b.hook("uuid-bob", "turn", STOP);
    assert_eq!(code, 0);
    assert!(
        out.is_empty(),
        "an empty inbox must inject nothing, got {out:?}"
    );
}

#[test]
fn a_subagent_is_ignored() {
    // A subagent has no independent inbox and would register as a phantom peer.
    let b = Board::new();
    b.run("uuid-alice", &["register", "--name", "alice"]);
    b.run("uuid-bob", &["register", "--name", "bob"]);
    b.run(
        "uuid-alice",
        &["send", "bob", "--subject", "s", "--body", "b"],
    );

    let (code, out) = b.hook(
        "uuid-bob",
        "turn",
        r#"{"hook_event_name":"SessionStart","agent_id":"sub-1"}"#,
    );
    assert_eq!(code, 0);
    assert!(
        out.is_empty(),
        "a subagent must receive nothing, got {out:?}"
    );
}

#[test]
fn hostile_stdin_never_produces_a_failure() {
    let b = Board::new();
    b.run("uuid-bob", &["register", "--name", "bob"]);

    for payload in [
        "",
        "not json at all",
        "{",
        "null",
        "[]",
        r#"{"hook_event_name":123}"#,
    ] {
        let (code, _) = b.hook("uuid-bob", "turn", payload);
        assert_eq!(code, 0, "payload {payload:?} must not fail the hook");
    }
}

#[test]
fn a_corrupt_database_does_not_fail_the_hook() {
    let b = Board::new();
    std::fs::write(&b.db, b"this is not a sqlite file at all").expect("write junk");

    let (code, out) = b.hook("uuid-b", "turn", START);
    assert_eq!(code, 0, "an unreadable board must not break the session");
    assert!(out.is_empty());
}

#[test]
fn a_missing_identity_does_not_fail_the_hook() {
    let b = Board::new();
    b.run("uuid-bob", &["register", "--name", "bob"]);

    // An empty agent means AMB_AGENT is removed entirely.
    let (code, out) = b.hook("", "turn", START);
    assert_eq!(
        code, 0,
        "a session with no identity must still start normally"
    );
    assert!(out.is_empty());
}

/// Seed a settings.json inside this board's private HOME.
fn seed_settings(b: &Board, body: &str) -> std::path::PathBuf {
    let path = b.home.join(".claude").join("settings.json");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path, body).expect("seed settings");
    path
}

#[test]
fn install_then_uninstall_round_trips_a_real_settings_file() {
    let b = Board::new();
    let original = r#"{"model":"opus","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"bash /other/tool.sh"}]}]}}"#;
    let settings = seed_settings(&b, original);

    b.run("uuid-a", &["install", "--mode", "turn"]);
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).expect("read")).expect("json");
    let dump = after.to_string();
    assert!(dump.contains("amb hook turn"), "our hook must be installed");
    assert!(
        dump.contains("/other/tool.sh"),
        "the other tool's hook must survive"
    );
    assert_eq!(after["model"], "opus", "unrelated settings must survive");
    assert!(
        settings.with_extension("json.amb-backup").exists(),
        "a backup must be written before touching the user's global config"
    );

    b.run("uuid-a", &["uninstall"]);
    let restored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).expect("read")).expect("json");
    assert_eq!(
        restored,
        serde_json::from_str::<serde_json::Value>(original).expect("json"),
        "uninstall must return the file to exactly its original content"
    );
}

/// **The symlink rule at the outermost layer, which is the one M20 says to suspect first.**
///
/// `write_if_unchanged` asserts this against the library. This drives the shipped binary, because
/// a settings file that is a symlink into a dotfile repository is the configuration the defect
/// actually occurs on, and a library test cannot see an installer that resolves the path itself.
///
/// Both halves are asserted here for the same reason they were one defect: `rename` publishes a
/// new inode at the target, so following the link and carrying the mode are the two things that
/// together make the write indistinguishable from an edit of the repository's own file.
#[cfg(unix)]
#[test]
fn install_writes_through_a_symlinked_settings_file_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let b = Board::new();
    let repo = b.home.join("dotfiles");
    std::fs::create_dir_all(&repo).expect("mkdir");
    let target = repo.join("settings.json");
    std::fs::write(&target, r#"{"model":"opus"}"#).expect("seed");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let link = b.home.join(".claude").join("settings.json");
    std::fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");

    b.run("uuid-a", &["install", "--mode", "turn"]);

    assert!(
        std::fs::symlink_metadata(&link)
            .expect("the link's own metadata")
            .file_type()
            .is_symlink(),
        "install replaced the symlink; whatever owns the target is now orphaned"
    );
    let through = std::fs::read_to_string(&target).expect("read target");
    assert!(
        through.contains("amb hook turn"),
        "the hooks landed somewhere other than the link's target: {through}"
    );
    assert!(
        through.contains("opus"),
        "the target's own settings were lost: {through}"
    );
    let mode = std::fs::metadata(&target)
        .expect("stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "install widened the mode to {mode:o}");
}

#[test]
fn installing_does_not_create_a_board() {
    // What makes a machine-wide install safe: after `amb install`, every session on the machine
    // runs the hook, and every one of them short-circuits until somebody actually sends
    // something. Installing must therefore not create the database itself.
    let b = Board::new();
    b.run("", &["install", "--mode", "monitor"]);

    assert!(
        !std::path::Path::new(&b.db).exists(),
        "install must not create a board"
    );
    assert!(
        b.home.join(".claude").join("settings.json").exists(),
        "but it must write the hooks"
    );
}

#[test]
fn installing_needs_no_agent_identity() {
    // Installing is machine setup, not participation. Requiring an identity would make it fail
    // outside a Claude session, which is exactly where a user would run it.
    let b = Board::new();
    b.run("", &["uninstall"]);
}

#[test]
fn dry_run_writes_nothing() {
    let b = Board::new();
    let settings = seed_settings(&b, "{}");

    let v = b.json("uuid-a", &["install", "--dry-run"]);
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["changed"], true, "it must report what it would do");
    assert_eq!(
        std::fs::read_to_string(&settings).expect("read"),
        "{}",
        "but write nothing"
    );
}

// ── The memory layer must not be able to degrade delivery ────────────────────
//
// D9 says mail delivery never breaks a session. Memory puts new work — reading a vault that may
// sit on someone else's disk, parsing files a human edits — behind the same guarantee. The
// isolation is *structural*: memory registers its own hook entry, and hook timeouts are per
// entry, so a memory layer that hangs burns its own budget. These assert the parts a process can
// show; `hooks::tests` asserts the entry separation itself.

const MEMORY_START: &str = r#"{"hook_event_name":"SessionStart"}"#;

#[test]
fn the_memory_hook_with_no_board_says_nothing_and_creates_nothing() {
    let b = Board::new();
    let (code, out) = b.mem_hook("uuid-a", MEMORY_START);
    assert_eq!(code, 0, "a hook must always succeed");
    assert!(out.is_empty(), "no board, no output: {out:?}");
    assert!(
        !std::path::Path::new(&b.db).exists(),
        "and no database for a session that never uses one"
    );
    assert!(
        !b.vault.exists(),
        "nor a vault directory for a session that never records anything"
    );
}

#[test]
fn the_memory_hook_survives_hostile_stdin() {
    let b = Board::new();
    b.run("uuid-a", &["register"]); // a board now exists
    for payload in [
        "",
        "not json at all",
        "{}",
        "[]",
        "null",
        r#"{"hook_event_name":42}"#,
        r#"{"hook_event_name":"PreToolUse","tool_input":"not an object"}"#,
        r#"{"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{"file_path":null}}"#,
    ] {
        let (code, _) = b.mem_hook("uuid-a", payload);
        assert_eq!(code, 0, "payload {payload:?} must not fail the hook");
    }
}

#[test]
fn an_unreadable_vault_is_reported_as_an_outage_rather_than_an_empty_one() {
    // Believing you are capturing when you are not is the failure claude-mem's own corpus
    // demonstrates: 85 queue items and 43 sessions stuck from one fortnight, after which the
    // system ran three more months and added 80,000 rows without ever surfacing them.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let b = Board::new();
        // A board must exist first: with none, silence is the *correct* answer and would mask
        // what this test is about.
        b.run("uuid-a", &["register"]);
        let dir = b.vault.join("projects").join("nest");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("2026-01-01-x.md"),
            "---\nscope: nest\ntitle: t\n---\n\nx\n",
        )
        .expect("write");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");

        let (code, out) = b.mem_hook("uuid-a", MEMORY_START);
        // Restore before any assertion can panic, or the temporary directory cannot be removed.
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));

        assert_eq!(code, 0, "an unreadable vault must not fail the hook");
        let text = injected(&out).expect("an outage is stated, not swallowed");
        assert!(text.contains("outage"), "{text}");
        assert!(
            !text.contains("no prior observations"),
            "an outage must not read as an empty vault: {text}"
        );
    }
}

#[test]
fn a_vault_path_that_is_a_file_does_not_fail_the_hook() {
    let b = Board::new();
    b.run("uuid-a", &["register"]);
    std::fs::write(&b.vault, "I am not a directory").expect("write");
    let (code, _) = b.mem_hook("uuid-a", MEMORY_START);
    assert_eq!(code, 0);
}

#[test]
fn a_broken_vault_does_not_stop_mail_from_being_delivered() {
    // The property D9 is actually about. Memory is a separate entry, so the delivery hook must
    // not so much as look at the vault — and this fails if anything ever merges the two.
    let b = Board::new();
    b.run("uuid-alice", &["register", "--name", "alice"]);
    b.run("uuid-bob", &["register", "--name", "bob"]);
    b.run(
        "uuid-alice",
        &[
            "send",
            "bob",
            "--subject",
            "still works",
            "--body",
            "mail is fine",
        ],
    );
    std::fs::write(&b.vault, "a file where a vault should be").expect("write");

    // The delivery hook, with AMB_VAULT pointed at that nonsense.
    let mut c = b.cmd_mem("uuid-bob");
    c.args(["hook", "turn"]);
    let (code, out) = common::with_stdin(c, STOP);
    assert_eq!(code, 0);
    let text = injected(&out).expect("mail must still be delivered");
    assert!(text.contains("still works"), "{text}");
}

#[test]
fn the_delivery_hook_never_writes_to_the_vault_and_the_memory_hook_never_marks_mail_delivered() {
    // Separation of the two concerns, asserted rather than assumed. Two hooks sharing one binary
    // is exactly the arrangement where one quietly starts doing the other's work.
    let b = Board::new();
    b.run("uuid-alice", &["register", "--name", "alice"]);
    b.run("uuid-bob", &["register", "--name", "bob"]);
    b.run(
        "uuid-alice",
        &[
            "send",
            "bob",
            "--subject",
            "unread",
            "--body",
            "still unread",
        ],
    );

    let mut c = b.cmd_mem("uuid-bob");
    c.args(["hook", "turn"]);
    common::with_stdin(c, STOP);
    assert!(
        !b.vault.exists(),
        "the delivery hook must not create a vault"
    );

    // And the memory hook must not consume Bob's mail: it is still deliverable afterwards.
    b.mem_hook("uuid-bob", MEMORY_START);
    let unread: i64 = b
        .sqlite()
        .query_row(
            "SELECT count(*) FROM reads WHERE agent = 'uuid-bob' AND delivered_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .expect("query");
    assert_eq!(
        unread, 1,
        "one offer, from the delivery hook only — memory must not touch read state"
    );
}

/// A binary older than the board must say so, and must still exit 0.
///
/// **This is the failure D48 records happening three times, and until now it was unreachable.**
/// `Error::SchemaVersion` fires only when the board is newer than the binary; `hook_main` used to
/// discard it and exit 0, so the session saw an empty inbox and nothing else. A detection that
/// cannot reach the person is not a detection (D58).
///
/// The board is stamped forward directly, which is exactly what a newer binary's migration does.
#[test]
fn a_binary_older_than_the_board_says_so_instead_of_going_quiet() {
    let b = Board::new();
    b.run("alice", &["register", "--name", "alice"]);

    let ahead = {
        let conn = b.sqlite();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("read version");
        conn.execute_batch(&format!("PRAGMA user_version = {}", v + 1))
            .expect("stamp forward");
        v + 1
    };

    let (code, out) = b.hook("alice", "session", START);
    assert_eq!(
        code, 0,
        "D9 is absolute: a hook exits 0 even while reporting"
    );

    let ctx = injected(&out).expect("the session must be told, not left with an empty inbox");
    assert!(
        ctx.contains("not receiving mail"),
        "the notice must name the consequence, not just the condition: {ctx}"
    );
    assert!(
        ctx.contains(&format!("schema {ahead}")),
        "it must name the board's version: {ctx}"
    );
    // **This assertion named the rule correctly and checked a different one** (D128). It read
    // `ctx.contains("cargo install")` under this same message — and `cargo install` writes
    // `~/.cargo/bin/amb`, not the `~/.local/bin/amb` the hooks invoke and that the notice prints
    // three lines above. So the test did not merely miss the defect, it *pinned* it: correcting
    // the message would have turned this red, and the red would have read as a regression.
    // D88's shape, in a test rather than in production.
    assert!(
        ctx.contains("./tools/install.sh"),
        "a report without the fix leaves the reader where they started: {ctx}"
    );
    assert!(
        !ctx.contains("cargo install"),
        "`cargo install` leaves the hook copy stale, so naming it here sends the reader round the \
         same loop (D94): {ctx}"
    );
    // The looping advice this notice must never carry. Until D141 `Error::SchemaVersion` itself
    // said the board was "safe to delete" — wrong here, because the stale copy recreates it at the
    // old version and a current session migrates it back up — and this notice deliberately diverged
    // from it (M28). D141 reconciled the two rather than leaving one copy drifted: the error now
    // names the binary too, so both surfaces agree and neither sends the reader round the loop.
    assert!(
        !ctx.contains("deleting is safe") && !ctx.contains("safe to delete"),
        "the notice must not repeat the advice that loops: {ctx}"
    );
}

/// Every other failure stays quiet. The fix must not turn one silence into constant noise.
#[test]
fn an_ordinary_hook_failure_still_says_nothing() {
    let b = Board::new();
    b.run("alice", &["register", "--name", "alice"]);
    // A corrupt board fails on open, like any transient or unactionable error.
    std::fs::write(&b.db, b"this is not a database").expect("clobber the board");

    let (code, out) = b.hook("alice", "session", START);
    assert_eq!(code, 0);
    assert_eq!(
        injected(&out),
        None,
        "only a stale binary speaks; anything else would be noise in every session: {out:?}"
    );
}

/// A hook whose arguments this build cannot parse still exits 0 and still says nothing.
///
/// **The layer D9's guarantee did not reach** (D97). Every other test in this file drives
/// `hook <mode>` correctly and then breaks something at *runtime* — hostile stdin, a corrupt
/// board, no identity, an unreadable vault. All of those enter `hook_main`, which is where the
/// exit-0 rule is written and mutation-tested. **A malformed argv never gets there**: `clap`
/// terminates the process during parsing, and its failure code is `2`.
///
/// `2` is not an arbitrary number to Claude Code. It is the one code the hook runner treats as a
/// *blocking* error: on `Stop` it "prevents Claude from stopping; continues the conversation",
/// and on `PreToolUse` it blocks the tool call. So a hook entry carrying a flag this build does
/// not know — one written by another version, or edited by hand, which D69 and D94 record as a
/// recurring condition — would have wedged the session rather than failing quietly.
///
/// M20's arithmetic: count the layers a rule passes through, count the layers that assert it. The
/// missing one was the outermost, because a test that drives the binary correctly cannot see it.
#[test]
fn a_hook_invoked_with_arguments_this_build_cannot_parse_exits_zero_and_is_silent() {
    let b = Board::new();
    b.run("alice", &["register", "--name", "alice"]);

    for bad in [
        // A flag from a hook entry this build does not know.
        vec!["hook", "turn", "--mode", "turn"],
        vec!["hook", "--unknown-flag"],
        // No mode at all: a required positional is missing.
        vec!["hook"],
        // **`--json` on a hook entry, which became load-bearing when the parse-error path learned
        // to answer in JSON.** That arm now writes to stdout, and stdout on `SessionStart` is fed
        // straight into a session's context — so the hook arm has to keep winning ahead of it.
        // `invoked_as_hook` reads argv[1], so these are the invocations that prove the ordering
        // rather than the flag.
        vec!["hook", "--json"],
        vec!["hook", "turn", "--json", "--unknown-flag"],
    ] {
        let out = b.try_run("alice", &bad);
        assert_eq!(
            out.status.code(),
            Some(0),
            "`amb {}` must exit 0 — exit 2 blocks a Stop hook and wedges the session",
            bad.join(" ")
        );
        assert!(
            out.stdout.is_empty(),
            "a hook that cannot parse must emit nothing; stdout on SessionStart becomes context: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // The presence row, so this is a truth table rather than a list of absences (M27): a
    // well-formed hook still works. Without it, a binary that exited 0 and printed nothing for
    // *every* invocation would pass everything above.
    let (code, _) = b.hook("alice", "session", START);
    assert_eq!(code, 0, "a well-formed hook still runs");
}

/// A Stop re-fire (`stop_hook_active: true`) gets silence, even with mail waiting.
///
/// The runner counts a Stop hook that injects context as blocking the turn from ending: it wakes
/// the model, the model answers, Stop fires again with `stop_hook_active: true`. Answering that
/// firing loops — observed at machine scale during two stale-binary windows (2026-08-27 and
/// 2026-08-31), when the arrival note printed on every Stop and five projects' sessions each
/// cycled to the platform's nine-block cap. Nothing is lost to the silence: delivery is a log
/// (D17), and the presence row below proves the first firing still speaks.
#[test]
fn a_stop_refire_is_answered_with_silence() {
    let b = Board::new();
    b.run("uuid-eve", &["send", "@", "--subject", "s", "--body", "b"]);

    // Presence first (M27): the same board, the same mail, a *first* firing — the banner comes.
    let (code, out) = b.hook("uuid-alice", "turn", r#"{"hook_event_name":"Stop"}"#);
    assert_eq!(code, 0);
    assert!(
        out.contains("unread"),
        "the first firing must deliver: {out}"
    );

    // The re-fire: mail is still unread (nothing acknowledged it), and the answer is nothing.
    let (code, out) = b.hook(
        "uuid-bob",
        "turn",
        r#"{"hook_event_name":"Stop","stop_hook_active":true}"#,
    );
    assert_eq!(code, 0, "silence must still be success — D9");
    assert_eq!(
        out, "",
        "a re-fire answered with context is a wake loop: {out}"
    );
}

/// **The `amb watch` hint is two conditions and both survived** (M56). It is appended only at
/// `SessionStart` and only when the installed mode is `monitor`, because it tells the session to
/// run a blocking command under its Monitor tool — advice that is wrong for a session whose
/// hooks fire on `Stop`, and noise on every later event.
///
/// `&&` relaxed to `||` appends it to every `SessionStart` *and* every monitor-mode `Stop`;
/// `== "monitor"` flipped to `!=` inverts which install gets it. A three-row truth table is the
/// smallest fixture that separates them: turn+start kills the flip, monitor+stop kills the `||`,
/// and monitor+start proves the line is reachable rather than absent for some other reason.
#[test]
fn the_watch_hint_reaches_a_monitor_session_at_start_and_nobody_else() {
    let b = Board::new();
    b.run("uuid-a", &["register", "--name", "alice"]);
    b.run("uuid-b", &["register", "--name", "bob"]);

    for (mode, payload, want, why) in [
        (
            "monitor",
            START,
            true,
            "a monitor install is told how to get mail immediately",
        ),
        (
            "turn",
            START,
            false,
            "a turn install has no Monitor tool to run it under",
        ),
        (
            "monitor",
            STOP,
            false,
            "and the advice is for the opening of a session, not every turn",
        ),
    ] {
        // Fresh mail per row: delivery is a log, so an offer already made is not re-rendered.
        b.run("uuid-a", &["send", "bob", "--subject", "s", "--body", "b"]);
        let (code, out) = b.hook("uuid-b", mode, payload);
        assert_eq!(code, 0, "a hook must always succeed");
        let text = injected(&out).unwrap_or_default();
        assert_eq!(
            text.contains("amb watch --timeout 300"),
            want,
            "{why} — mode={mode} payload={payload} produced {text:?}"
        );
    }
}

/// **A vendor that exports no session variable was a silent no-op, and `doctor` said it was fine**
/// (D113).
///
/// Identity was environment-only. Claude Code and Gemini CLI both export a variable, so both
/// worked — and the other agent CLIs whose hooks could host `amb` today mostly do not: their
/// payloads carry the id and their environments carry nothing. On those, every hook fired, found
/// no identity, exited 0 under D9's guarantee and delivered nothing at all. `amb install --vendor`
/// would succeed over an installation that could never work, which is this project's signature
/// failure at the largest scale it has occurred.
///
/// Driven through the real binary with the environment genuinely stripped, because that is the
/// only place the defect existed: `resolve_from` and `payload_session_id` are both pure and
/// neither was wrong. The wiring was.
#[test]
fn a_session_whose_vendor_exports_no_variable_is_still_reached_through_its_payload() {
    let b = Board::new();
    b.run("uuid-sender", &["register", "--name", "sender"]);
    b.run(
        "uuid-sender",
        &[
            "send",
            "@",
            "--subject",
            "waiting",
            "--body",
            "for whoever arrives",
        ],
    );

    // No AMB_AGENT and no vendor variable — the shape of a Qwen, Codex or Copilot session.
    // `cmd_unscoped("")` already strips AMB_AGENT and Claude's variable; Gemini's is removed here
    // so the fixture is stripped of *every* shipped vendor's, not just the one this host exports.
    let mut cmd = b.cmd_unscoped("");
    cmd.args(["hook", "turn"])
        .env("AMB_PROJECT", "nest")
        .env_remove("GEMINI_SESSION_ID");
    let (code, out) = common::with_stdin(
        cmd,
        r#"{"hook_event_name":"SessionStart","session_id":"payload-only-1"}"#,
    );
    assert_eq!(code, 0, "the hook always exits 0 (D9)");
    assert!(
        out.contains("waiting"),
        "mail must reach a session identified only by its payload: {out}"
    );

    // And the guarantee is intact where there is genuinely nothing to identify: silence, not a
    // crash, and above all not a shared blank identity.
    let mut bare = b.cmd_unscoped("");
    bare.args(["hook", "turn"])
        .env("AMB_PROJECT", "nest")
        .env_remove("GEMINI_SESSION_ID");
    let (code, out) = common::with_stdin(bare, r#"{"hook_event_name":"SessionStart"}"#);
    assert_eq!(code, 0, "no identity anywhere is still exit 0");
    assert!(
        out.trim().is_empty(),
        "and says nothing rather than inventing an agent: {out:?}"
    );
}

/// **An identity without a vendor is worse than no session at all** (D114).
///
/// D113 let a payload-only CLI be identified, and it then registered and appeared *alive* on the
/// board — while `vendors::detect` still read `session_env` alone, found nothing, and fell back to
/// Claude Code. Every arm downstream compares against that vendor's spellings, so a session
/// sending `AfterTool` matched no arm: no claim recorded, no `SessionEnd` lapse (D109), and
/// Claude's `edit_tools` would have applied if it had been reached. A peer running `amb claims`
/// saw a working session editing nothing. Absence is honest; a live session recording nothing is
/// not.
///
/// The control is the point. Both arms are identical but for the event spelling, so a run where
/// *neither* records proves nothing about the treatment — which is exactly what my first two
/// attempts at this probe did, for unrelated reasons (no board existed, then relative paths).
#[test]
fn a_claim_is_recorded_under_the_vendors_own_event_spelling_not_only_claudes() {
    let b = Board::new();
    b.run("uuid-seed", &["register", "--name", "seed"]);
    let file = b.cwd.join("edited.rs");
    std::fs::write(&file, "// edited\n").expect("write");
    let path = file.to_string_lossy().to_string();

    let fire = |event: &str, tool: &str, session: &str| {
        let mut cmd = b.cmd_unscoped("");
        cmd.args(["hook", "turn"])
            .env("AMB_PROJECT", "nest")
            .env_remove("GEMINI_SESSION_ID");
        let payload = format!(
            r#"{{"hook_event_name":"{event}","session_id":"{session}","tool_name":"{tool}","tool_input":{{"file_path":"{path}"}}}}"#
        );
        let (code, _) = common::with_stdin(cmd, &payload);
        assert_eq!(code, 0, "{event}: the hook always exits 0 (D9)");
    };

    // Control: Claude's vocabulary, which worked before this fix and must keep working.
    fire("PostToolUse", "Edit", "sess-claude");
    let claims = b.run("uuid-seed", &["claims", "--all"]);
    assert!(
        claims.contains("edited.rs"),
        "the control must record, or this test compares two failures: {claims}"
    );

    // Treatment: Gemini's vocabulary from a session with no environment variable at all.
    fire("AfterTool", "write_file", "sess-gemini");
    let both = b.run("uuid-seed", &["claims", "--all"]);
    let holders = both.lines().filter(|l| l.contains("edited.rs")).count();
    assert_eq!(
        holders, 2,
        "both sessions edited the same file and both must hold a claim on it: {both}"
    );
}

/// **The whole D111 phase-3 promise, end to end, for the vendors that need it** (D115).
///
/// D113 gave payload-only CLIs an identity and D114 gave them a vendor — but `parse_manifest`
/// still refused any manifest without `session_env`, so the one route a stranger has to add their
/// CLI was closed to the majority of the field. The refusal's stated reason ("no session of this
/// vendor can ever be identified") had been false since D113 and nothing went red, because the
/// test beside it asserted the refusal rather than the rule.
///
/// **This asserts at the outermost layer on purpose** (M20). The unit test in `vendors.rs` proves
/// `parse_manifest` accepts the document; only this one proves that accepting it makes a claim
/// appear, through the real binary, across the four seams the chain actually crosses: the loader
/// reads the file, `vendor_for_event` routes `NomadAfterTool`, `resolve_from` takes the id from
/// the payload, and `edited_path` gates on *this vendor's* tool names rather than Claude's. A
/// library test cannot see any of the last three.
///
/// The control arm is Claude's vocabulary, for the reason its sibling above gives: a run where
/// neither arm records proves nothing about the treatment.
#[test]
fn a_manifest_vendor_that_exports_no_variable_still_records_a_claim() {
    let b = Board::new();
    b.run("uuid-seed", &["register", "--name", "seed"]);
    let file = b.cwd.join("nomad.rs");
    std::fs::write(&file, "// edited\n").expect("write");
    let path = file.to_string_lossy().to_string();

    // No `session_env` at all — the field whose absence was refused. Its event spellings are its
    // own, which is what `parse_manifest` now requires of a vendor with no variable: something
    // has to be able to route a hook to it.
    let vendors = b.cwd.join("vendors");
    std::fs::create_dir_all(&vendors).expect("mkdir");
    std::fs::write(
        vendors.join("nomad.json"),
        r#"{
          "id": "nomad-cli",
          "label": "Nomad CLI",
          "config_dir": ".nomad",
          "settings_file": "settings.json",
          "events": {
            "session_start": "NomadBegin", "turn_end": "NomadDone",
            "tool_post": "NomadAfterTool", "session_end": "NomadFinish",
            "tool_pre": "NomadBeforeTool"
          },
          "edit_tools": ["put_file", "patch"]
        }"#,
    )
    .expect("write manifest");

    let fire = |event: &str, tool: &str, session: &str| {
        let mut cmd = b.cmd_unscoped("");
        cmd.args(["hook", "turn"])
            .env("AMB_PROJECT", "nest")
            .env("AMB_VENDORS", &vendors)
            .env_remove("GEMINI_SESSION_ID");
        let payload = format!(
            r#"{{"hook_event_name":"{event}","session_id":"{session}","tool_name":"{tool}","tool_input":{{"file_path":"{path}"}}}}"#
        );
        let (code, _) = common::with_stdin(cmd, &payload);
        assert_eq!(code, 0, "{event}: the hook always exits 0 (D9)");
    };

    // Control: Claude's vocabulary, which is unaffected by any of this and must stay unaffected.
    fire("PostToolUse", "Edit", "sess-claude");
    let claims = b.run("uuid-seed", &["claims", "--all"]);
    assert!(
        claims.contains("nomad.rs"),
        "the control must record, or this test compares two failures: {claims}"
    );

    // Treatment: a vendor amb learned about from a file, whose session exports nothing and whose
    // tool is named in no shipped descriptor.
    fire("NomadAfterTool", "put_file", "sess-nomad");
    let both = b.run("uuid-seed", &["claims", "--all"]);
    let holders = both.lines().filter(|l| l.contains("nomad.rs")).count();
    assert_eq!(
        holders, 2,
        "a payload-only manifest vendor must hold a claim beside the control: {both}"
    );
}

/// **A `@@` from another project is counted, not spelled out — asserted at the outermost layer.**
///
/// D130 withholds the content and D134 caps the notice at one mention. Both rules were guarded at
/// two layers and not at the third: `delivery`'s tests render without a database, `messages`' test
/// queries without a renderer, and nothing drove a foreign global through the shipped binary. M20
/// is explicit that the outermost layer is the one to suspect first, "because a library test is
/// cheaper to write and therefore usually the one that exists" — which is exactly how this gap
/// arose. It was found by an altitude review of the two commits, not by the suite.
///
/// The two failure directions this closes are both catalogued. If the renderer's rule and the SQL
/// cap ever disagree, either the notice never drains (D134's defect returning) or a message that
/// *was* spelled out retires after one offer (D33's shape). Only a test that runs both halves
/// against one board can see either.
#[test]
fn a_foreign_global_is_counted_once_and_never_spelled_out() {
    let b = Board::new();
    b.run("uuid-alice", &["register", "--name", "alice"]);

    // The sender lives somewhere else, which is the whole premise.
    b.cmd("uuid-cl")
        .env("AMB_PROJECT", "codelore")
        .args(["register", "--name", "cl"])
        .output()
        .expect("register");
    b.cmd("uuid-cl")
        .env("AMB_PROJECT", "codelore")
        .args(["send", "@@", "--subject", "cargo HOLD", "--body", "detail"])
        .output()
        .expect("send");

    let (code, out) = b.hook("uuid-alice", "turn", STOP);
    assert_eq!(code, 0, "D9 is absolute");
    let first = injected(&out).expect("the reader must be told something exists");

    assert!(
        first.contains("1 broadcast(s) to every project"),
        "the count must reach the reader: {first}"
    );
    assert!(
        first.contains("codelore"),
        "and name where it came from, or a bare count cannot be triaged: {first}"
    );
    assert!(
        !first.contains("cargo HOLD"),
        "the content belongs in `amb inbox`, not in an unrelated project's context: {first}"
    );

    // **Offered once.** Nothing drains this notice but the cap, so a second turn must be silent.
    let (code, out) = b.hook("uuid-alice", "turn", STOP);
    assert_eq!(code, 0, "D9 is absolute");
    let second = injected(&out).unwrap_or_default();
    assert!(
        !second.contains("broadcast(s) to every project"),
        "a notice repeated every turn is D24's defect in miniature (D134): {second}"
    );

    // **And the escape hatch the notice points at still has every word.** A fix that quietened the
    // hook by also hiding the mail would be strictly worse than the defect it replaced.
    let inbox = b.run("uuid-alice", &["inbox"]);
    assert!(
        inbox.contains("cargo HOLD"),
        "`amb inbox` must still hold what the hook withheld: {inbox}"
    );
}

/// D69's regression, pinned at the layer it actually happened on: the real binary, a real
/// settings file.
///
/// **This is the one that was missing.** `hooks.rs` has always had pure tests over
/// `plan_install`, and the failure still shipped — because it was never about the plan being
/// wrong. It was about which plan a plain `amb install` asks for. Only a test that spells the
/// argv the way a person does can see that, which is M20's rule: count the layers the rule passes
/// through, and suspect the outermost.
#[test]
fn a_later_install_leaves_the_memory_hooks_alone() {
    let b = Board::new();
    let settings = seed_settings(&b, "{}");
    let memory_entries = |label: &str| -> usize {
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).expect("read")).expect("json");
        let n = doc.to_string().matches("amb hook memory").count();
        println!("{label}: {n} memory entries");
        n
    };

    b.run("uuid-a", &["install", "--mode", "turn", "--memory"]);
    let installed = memory_entries("after --memory");
    assert!(installed > 0, "fixture: the memory hooks must be installed");

    // The exact command that caused D69: an unrelated mode change, with no memory flag.
    let out = b.run("uuid-a", &["install", "--mode", "session"]);
    assert_eq!(
        memory_entries("after a plain install"),
        installed,
        "a plain `amb install` must not remove the memory hooks"
    );
    assert!(
        !out.contains("(memory)"),
        "and must not mention them at all, since it changed nothing about them: {out}"
    );

    // The presence row: removal is still reachable, and still says so. Without this the
    // assertions above would also pass on a build where `--no-memory` did nothing.
    let out = b.run("uuid-a", &["install", "--mode", "session", "--no-memory"]);
    assert_eq!(memory_entries("after --no-memory"), 0);
    assert!(
        out.contains("(memory)"),
        "removing them must be announced: {out}"
    );
}

/// Every hook mode still exits 0 when its reader has gone away.
///
/// **This is D9's invariant against a condition nothing in the suite had ever created**, and it
/// was already broken before the `SIGPIPE` work went anywhere near it: a `Stop` hook whose stdout
/// pipe was closed exited **101** with a Rust backtrace notice on stderr, inside somebody else's
/// session. `println!` panics on any stdout error, and a write to a pipe with no reader fails
/// immediately with `EPIPE` whatever its size — which is why buffer arithmetic is not what makes
/// this reproduce, and why a small fixture sees it just as well as a large one.
///
/// **Enumerated over the modes rather than asserted on one**, which is M23's rule: the first fix
/// routed two of the three hook writes through the safe emitter and the third — the delivery path
/// every installed `Stop` hook actually takes — was found only because this test named the mode
/// it used. Fixing one instance trains attention on the thing fixed rather than on its siblings.
///
/// [`crate::common::Board::cmd_mem`] for `memory`, which needs a vault or it returns before it
/// would print anything and the row proves nothing.
#[test]
fn no_hook_mode_panics_when_its_reader_has_gone_away() {
    let b = Board::new();
    b.run("uuid-alice", &["register", "--name", "alice"]);
    b.run("uuid-bob", &["register", "--name", "bob"]);
    for i in 0..12 {
        b.run(
            "uuid-alice",
            &[
                "send",
                "bob",
                "--subject",
                &format!("subject {i}"),
                "--body",
                "x",
            ],
        );
    }

    for mode in ["session", "turn", "monitor", "memory"] {
        let mut c = if mode == "memory" {
            b.cmd_mem("uuid-bob")
        } else {
            b.cmd("uuid-bob")
        };
        c.args(["hook", mode]);
        c.stdin(std::process::Stdio::piped());
        c.stdout(std::process::Stdio::piped());
        c.stderr(std::process::Stdio::piped());
        let mut child = c.spawn().expect("spawn");
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("stdin");
            let _ = stdin.write_all(START.as_bytes());
        }
        // The reader goes away before the child writes a byte.
        drop(child.stdout.take());
        let out = child.wait_with_output().expect("wait");
        let stderr = String::from_utf8_lossy(&out.stderr);

        assert_eq!(
            out.status.code(),
            Some(0),
            "hook {mode}: D9 requires exit 0 even when the reader has gone \
             (signal {:?}): {stderr}",
            std::os::unix::process::ExitStatusExt::signal(&out.status)
        );
        assert!(
            !stderr.contains("panicked"),
            "hook {mode}: a panic reached somebody else's session: {stderr}"
        );
    }
}

/// The stale-binary notice is written on the same terms as everything else a hook emits.
///
/// **Written because the guard on that line could not be proven by deleting it.** Reverting it to
/// `println!` left `no_hook_mode_panics_when_its_reader_has_gone_away` green, because that
/// fixture's board is never newer than the binary and the branch is never evaluated. A guard
/// whose test cannot reach it is M17's shape, and "known residual" is not a third state — so this
/// reaches it, by stamping the board forward exactly as
/// `a_binary_older_than_the_board_says_so_instead_of_going_quiet` does.
///
/// The condition it covers is not hypothetical: this is the notice a session gets *because* its
/// copy of `amb` is stale, which is the one moment the reader is most likely to be a pipeline
/// somebody is debugging with.
#[test]
fn the_stale_binary_notice_survives_a_reader_that_has_gone_away() {
    let b = Board::new();
    b.run("alice", &["register", "--name", "alice"]);
    {
        let conn = b.sqlite();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("read version");
        conn.execute_batch(&format!("PRAGMA user_version = {}", v + 1))
            .expect("stamp forward");
    }
    // The fixture reaches the branch: with a reader attached, the notice is actually produced.
    let (code, out) = b.hook("alice", "session", START);
    assert_eq!(code, 0);
    let ctx = injected(&out).expect("the notice must be emitted at all, or this proves nothing");
    assert!(ctx.contains("not receiving mail"), "{ctx}");

    // And now with nobody on the other end.
    let mut c = b.cmd("alice");
    c.args(["hook", "session"]);
    c.stdin(std::process::Stdio::piped());
    c.stdout(std::process::Stdio::piped());
    c.stderr(std::process::Stdio::piped());
    let mut child = c.spawn().expect("spawn");
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(START.as_bytes());
    }
    drop(child.stdout.take());
    let out = child.wait_with_output().expect("wait");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a stale binary reporting itself must still exit 0: {stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// The reader's `crossSessionInbound` policy decides whether `amb` delivers at all (D149).
///
/// **`amb` is a second channel into the same context the host's own control governs**, and it
/// never consulted that control — so a reader who set `refuse` still received peer mail through
/// us. This drives the real binary through a real settings file, because the defect was never in
/// the policy arithmetic: it was that nothing read the file.
///
/// The `accept` row is the one that makes the others mean something. Without it these assertions
/// would also pass on a build that had stopped delivering entirely.
#[test]
fn the_hosts_inbound_policy_decides_whether_mail_is_delivered() {
    for (setting, expect_bodies, expect_notice) in [
        (None, true, false),
        (Some("accept"), true, false),
        (Some("hold"), false, true),
        (Some("refuse"), false, false),
        // Unrecognised holds rather than delivers: the host's own rule, and failing open would be
        // `amb` reading a value it cannot parse as permission.
        (Some("sometimes"), false, true),
    ] {
        let b = Board::new();
        b.run("uuid-alice", &["register", "--name", "alice"]);
        b.run("uuid-bob", &["register", "--name", "bob"]);
        b.run(
            "uuid-alice",
            &[
                "send",
                "bob",
                "--subject",
                "the subject",
                "--body",
                "the body",
            ],
        );
        if let Some(v) = setting {
            seed_settings(&b, &format!(r#"{{"crossSessionInbound":"{v}"}}"#));
        }

        let (code, out) = b.hook("uuid-bob", "turn", STOP);
        assert_eq!(code, 0, "{setting:?}: a hook always exits 0");
        let ctx = injected(&out).unwrap_or_default();

        assert_eq!(
            ctx.contains("the subject"),
            expect_bodies,
            "{setting:?}: delivery of the message itself: {ctx:?}"
        );
        assert_eq!(
            ctx.contains("held rather than delivered"),
            expect_notice,
            "{setting:?}: the held notice: {ctx:?}"
        );
        if expect_notice {
            assert!(
                ctx.contains("amb inbox"),
                "{setting:?}: a hold must still name the way to the mail: {ctx:?}"
            );
        }
        if setting == Some("refuse") {
            assert!(ctx.is_empty(), "refuse spends no context at all: {ctx:?}");
        }

        // **Nothing was marked delivered, so nothing was charged an offer it never got.** The
        // back-off retires a message after MAX_OFFERS (D23); counting a suppressed injection
        // would retire it unread, which is the silence this whole feature is about.
        let sent = b.json("uuid-alice", &["sent"]);
        assert_eq!(
            sent["direct_handed"].as_u64().unwrap_or(0) > 0,
            expect_bodies,
            "{setting:?}: an offer is recorded only when one was made: {sent}"
        );
    }
}

//! `--attach <path>`: a verifiable reference to a file, so a message cites bytes rather than
//! transcribing them (D142).
//!
//! **The bytes never touch the board.** D15 keeps the board disposable and `DECISIONS.md` already
//! rejected putting a new class of content on it (the query-text rejection at D131's site names the
//! same hazard: user content on a path `redact.rs` does not cover, in a database that is meant to be
//! deletable). What is recorded is a **sha256** the reader checks against their own copy — with
//! `sha256sum` from coreutils, needing no `amb` to verify it. That interoperability is the whole
//! reason the hash is sha256 rather than something faster: the verifier is a tool present on every
//! machine, and a blake3 digest would need one the reader may not have.
//!
//! **Not a trust boundary.** `amb` computes the hash from a real file at send time, but the block is
//! then ordinary body text (D98), so a hostile sender can hand-type a false one — which is exactly
//! what the untrusted-content banner at the point of consumption already governs. The value is for
//! *cooperating* senders: an honest `--attach` lets the reader detect a citation that has gone
//! stale, which prose cannot — the failure a session evaluating the board reported three times, each
//! a hand-written claim false in a way its writer could not see.
//!
//! Functional core: [`render_block`] is pure and exhaustively testable; [`read`] is the one
//! function that touches the filesystem, and the NIST vectors are asserted against it directly
//! rather than against a pure stand-in that does not ship.

use crate::error::Error;
use sha2::{Digest, Sha256};

/// A file's provenance: the path as the sender named it, its exact size, and the digest that
/// identifies its bytes.
pub struct Attachment {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Lowercase hex of a finished digest.
///
/// Hand-rolled hex rather than a `hex` crate: one dependency for `{:02x}` in a loop is the
/// unused-surface the gate's `check_unused_deps` exists to refuse. A wrong digest would corrupt
/// every provenance record silently — the exact class of failure this project treats as its worst
/// — so `attaching_a_file_matches_the_published_sha256_vectors` asserts the shipped path against
/// the published NIST answers rather than against a second implementation of the same idea.
fn hex_of(digest: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(64);
    for b in digest.as_ref() {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Read a file and record its provenance.
///
/// An unreadable path is an **error**, never a silent omission: the sender named it on purpose, and
/// a dropped attachment would be precisely the silence this project's failures keep taking — a
/// message that looks sent while citing nothing. Reuses [`Error::Io`] as `--body-file` does for the
/// sibling case of a path that will not read.
///
/// **Streamed rather than read whole, because the whole file is never needed.** `std::fs::read`
/// cost one resident byte per file byte: a 300 MB attachment measured 319,291,392 bytes of
/// maximum resident set, to compute a 32-byte digest and a length. Nothing is stored but the
/// digest and the count, so the file only ever has to pass *through* memory.
///
/// `bytes` is counted as the buffer passes rather than taken from `metadata()`, so it describes
/// exactly what was hashed. A file that grows or shrinks under us then reports its own truth
/// instead of a length that disagrees with the digest beside it — the two fields are rendered on
/// one line as a provenance record, and a reader checks them together with `wc -c`.
pub fn read(path: &str) -> Result<Attachment, Error> {
    use std::io::Read;
    let io = |source| Error::Io {
        context: format!("reading the attachment {path}"),
        source,
    };
    let mut file = std::fs::File::open(path).map_err(io)?;
    let mut hasher = Sha256::new();
    let mut bytes: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        bytes += n as u64;
    }
    Ok(Attachment {
        path: path.to_string(),
        bytes,
        sha256: hex_of(hasher.finalize()),
    })
}

/// Render attachments as a block appended to a message body, or `""` for none.
///
/// Exact bytes rather than a human-rounded size: a provenance record is precise, and the reader
/// compares it with `wc -c`. The `sha256:` prefix names the algorithm the reader runs, matching the
/// `algo:hex` convention (OCI, git) so it reads as verifiable rather than decorative.
///
/// **The path is contained, because this block has a grammar of its own** (M23). One attachment is
/// one line — the property [`each_attachment_is_its_own_line`] names and a reader counts on. A path
/// is sender-written and a filename may legally contain a newline on Unix, so `--attach $'ok.rs\n
/// secrets.env · 4096 bytes · sha256:00…'` rendered *two* entries from one file, the second wholly
/// fabricated and identical in shape to a real one. `quoted_block` downstream keeps it inside the
/// `> ` region so it never reaches column zero — this is not D90's voice forgery — but by then the
/// forged line is indistinguishable from a true one, which is the half containment at the caller
/// cannot fix.
///
/// **[`crate::delivery::flattened`] rather than [`crate::delivery::quoted`]**, deliberately.
/// `quoted` is built for an injection field: it also collapses space runs and truncates at
/// `QUOTED_MAX`, and both are wrong here — a reader runs `sha256sum <path>`, so a path silently
/// re-spaced or cut at 240 characters is a citation they cannot follow. Reusing the *predicate*
/// keeps one definition of "what breaks a line" (M28) while leaving the path otherwise exact.
///
/// `flattened` was this module's own private `contained` until `claims` needed the identical rule
/// for the identical reason; it now lives beside the predicate it is built on.
pub fn render_block(attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let mut s = String::from("\n\n── attached ──");
    for a in attachments {
        s.push_str(&format!(
            "\n{} · {} bytes · sha256:{}",
            crate::delivery::flattened(&a.path),
            a.bytes,
            a.sha256
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The property that makes streaming safe: the chunked hash equals the whole-file hash.
    ///
    /// **Across a buffer boundary specifically.** A digest fed in 64 KiB chunks is only equal to
    /// one fed the whole slice if every chunk is passed in order and none is dropped or repeated —
    /// and the sizes below straddle the boundary in both directions, so an off-by-one in the loop
    /// cannot pass. `reference_sha256` is the whole-slice form the streaming one is measured against, and
    /// the vectors above pin both; this asserts the new path against the old one rather than against a
    /// second hand-written expectation, which would drift.
    ///
    /// `bytes` is asserted alongside, because the two are rendered on one line as a provenance
    /// record and a reader checks them together.
    #[test]
    fn streaming_a_file_hashes_and_counts_it_exactly_as_reading_it_whole_would() {
        let dir = tempfile::tempdir().expect("tempdir");
        const BUF: usize = 64 * 1024;
        for len in [0, 1, BUF - 1, BUF, BUF + 1, 3 * BUF + 7] {
            // Not a constant byte: a loop that re-hashed one chunk twice would still agree with
            // itself on a uniform file. The pattern makes position matter.
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let path = dir.path().join(format!("f{len}"));
            std::fs::write(&path, &data).expect("write");
            let a = read(path.to_str().expect("utf8")).expect("read");
            assert_eq!(
                a.sha256,
                reference_sha256(&data),
                "digest differs at len {len}"
            );
            assert_eq!(a.bytes, len as u64, "byte count differs at len {len}");
        }
    }

    /// An unreadable path is still an error rather than a silent zero-byte attachment.
    ///
    /// The streaming rewrite moved the failure from `fs::read` to `File::open`, and an empty file
    /// and a missing one now reach the same loop. Nothing must have degraded into "0 bytes,
    /// sha256 of nothing" — which is a *valid-looking* provenance record for a file that is not
    /// there, and exactly the silence this module's docstring refuses.
    #[test]
    fn a_missing_attachment_is_an_error_and_not_an_empty_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nope");
        assert!(read(missing.to_str().expect("utf8")).is_err());

        // The presence row: a genuinely empty file is a legal attachment and hashes as one.
        let empty = dir.path().join("empty");
        std::fs::write(&empty, b"").expect("write");
        let a = read(empty.to_str().expect("utf8")).expect("an empty file is readable");
        assert_eq!(a.bytes, 0);
        assert_eq!(a.sha256, reference_sha256(b""));
    }

    /// Hash `data` the way the old whole-file implementation did, as a reference for the
    /// streaming one to be measured against.
    ///
    /// **Test-only, and that is the point.** This was `pub fn sha256_hex` until `read` started
    /// streaming, at which moment nothing in production called it — dead public API reached only
    /// by its own tests, which is the arm of `find_unread_fields.py` that matters and the shape
    /// D23, D39 and D45 each record. Kept rather than deleted because a comparison against a
    /// *different* implementation is exactly what makes the streaming test meaningful; folding it
    /// into `read` would leave that test comparing `read` with itself.
    fn reference_sha256(data: &[u8]) -> String {
        hex_of(Sha256::digest(data))
    }

    /// The digest is correct, checked against the published NIST vectors — **through `read`**.
    ///
    /// **This is the load-bearing test of the whole feature.** A wrong sha256 would not fail — it
    /// would produce a plausible 64-hex string that no reader's `sha256sum` matches, turning every
    /// attachment into a false staleness alarm. A hand-rolled hex loop is exactly where an
    /// off-by-one nibble hides, so the assertion is byte-for-byte against known answers.
    ///
    /// **It asserts the shipped path, and it used to assert a stand-in.** The vectors were checked
    /// against a pure `sha256_hex(&[u8])`, which was the production path until `read` began
    /// streaming in 64 KiB chunks — after which the load-bearing test guarded a function that no
    /// longer ran, and the streaming path was pinned only transitively. A file costs a temp
    /// directory and buys a direct claim about the bytes a reader will actually check.
    #[test]
    fn attaching_a_file_matches_the_published_sha256_vectors() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (bytes, expected) in [
            (
                &b""[..],
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                &b"abc"[..],
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            // 56 bytes, the vector that crosses a padding block boundary.
            (
                &b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"[..],
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ] {
            let path = dir.path().join(format!("v{}", bytes.len()));
            std::fs::write(&path, bytes).expect("write");
            let a = read(path.to_str().expect("utf8")).expect("read");
            assert_eq!(a.sha256, expected, "{} byte vector", bytes.len());
            assert_eq!(a.bytes, bytes.len() as u64);
            // The reference agrees, which is what licenses its use in the streaming test below.
            assert_eq!(reference_sha256(bytes), expected);
        }
    }

    /// The digest is over the exact bytes, so any change to the content changes the hash — the one
    /// property staleness detection rests on.
    #[test]
    fn a_single_byte_change_changes_the_digest() {
        assert_ne!(reference_sha256(b"abc"), reference_sha256(b"abd"));
    }

    /// No attachments render nothing — the block is absent, not an empty heading, so an ordinary
    /// message carries no residue.
    #[test]
    fn no_attachments_render_an_empty_string() {
        assert_eq!(render_block(&[]), "");
    }

    /// A rendered block names the path, the exact byte count, and the full digest — the three
    /// things a reader needs to verify, none abbreviated.
    #[test]
    fn a_block_carries_path_size_and_the_whole_digest() {
        let a = Attachment {
            path: "src/parse.rs".into(),
            bytes: 4321,
            sha256: reference_sha256(b"abc"),
        };
        let block = render_block(std::slice::from_ref(&a));
        assert!(block.contains("── attached ──"), "{block}");
        assert!(block.contains("src/parse.rs"), "{block}");
        assert!(block.contains("4321 bytes"), "{block}");
        assert!(
            block.contains(
                "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            ),
            "the whole digest must render, not a prefix a reader cannot compare: {block}"
        );
        // Whole-shape, not only presence: the block opens with the separator on its own lines, so
        // a future edit that inlined it into prose would be caught (M24's rule).
        assert!(block.starts_with("\n\n── attached ──\n"), "{block:?}");
    }

    /// A newline in a path cannot forge a second attachment entry (M23).
    ///
    /// **The sibling test below asserts the same invariant and cannot reach this case**, because
    /// its fixture uses clean paths — M17's shape, a guard whose input never arrives at it. A
    /// filename may legally contain a newline on Unix, and `--attach` accepts whatever reads, so
    /// this is the input that decides whether "one attachment, one line" is a rule or a comment.
    /// Confirmed red against the shipped binary before containment: `amb read` showed two entries,
    /// the fabricated one carrying a plausible size and digest.
    ///
    /// Counted as **lines**, and the first draft of this test counted something else and proved
    /// nothing. Filtering for lines containing `" bytes · sha256:"` stays green with the guard
    /// deleted: the newline puts `ok.rs` on its own line but leaves the forged text and the real
    /// `· 5 bytes · sha256:…` sharing the next one, so that filter finds exactly one line either
    /// way. Verified by removing the containment and watching it pass — the rule this project
    /// keeps for guards, applied to the guard's own test.
    #[test]
    fn a_newline_in_a_path_cannot_forge_a_second_attachment_entry() {
        let a = Attachment {
            path: "ok.rs\nsecrets.env · 4096 bytes · sha256:0000".into(),
            bytes: 5,
            sha256: reference_sha256(b"hello"),
        };
        let block = render_block(std::slice::from_ref(&a));
        // The presence row: the block rendered at all and carries the true digest, so the count
        // below is not vacuously satisfied by an empty string (M27 — an absence-only assertion has
        // an unproven premise).
        assert!(block.contains("── attached ──"), "{block:?}");
        assert!(block.contains(&reference_sha256(b"hello")), "{block:?}");
        assert_eq!(
            entry_lines(&block),
            1,
            "one attachment must occupy exactly one line: {block:?}"
        );
    }

    /// Lines of a rendered block that are neither the leading blanks nor the heading — one per
    /// attachment, which is the whole grammar.
    fn entry_lines(block: &str) -> usize {
        block
            .lines()
            .filter(|l| !l.is_empty() && !l.contains("── attached ──"))
            .count()
    }

    /// Two attachments render one line each, so a message citing several files stays legible.
    #[test]
    fn each_attachment_is_its_own_line() {
        let mk = |p: &str| Attachment {
            path: p.into(),
            bytes: 1,
            sha256: reference_sha256(b"x"),
        };
        let block = render_block(&[mk("a.rs"), mk("b.rs")]);
        assert_eq!(block.matches("sha256:").count(), 2, "{block}");
        assert!(
            block.contains("\na.rs · ") && block.contains("\nb.rs · "),
            "{block}"
        );
    }
}

# Provenance of `docs/UAR_MASTER_PLAN.md`

This file exists so the specification is **not** modified by its own audit trail. `UAR_MASTER_PLAN.md` is
verbatim content. Everything about where it came from lives here.

## What it is

`docs/UAR_MASTER_PLAN.md` is the original **`# Project Master Prompt: UAR — Unified Application Runtime`** —
the document that started this project and defines its architecture. It is the authoritative specification:
milestone order (§6), subsystem boundaries (§3.A–I), core principles (§2.1–2.10), persistence capabilities
(§3.E), engineering rules (§7) and the research questions (§8). Where a plan, a report, a README or an
implementation disagrees with it, the master plan wins, and any change to what it demands needs explicit
approval from the project owner (§7 rule 9: *"Do not silently change previously agreed architectural
principles."*).

## Where it came from

The document was never committed to this repository. It survived only as a pasted-attachment file in the
editor's temporary directory, submitted by the project owner as the first message of the UAR session:

| Fact | Value |
|---|---|
| Recovered from | `%LOCALAPPDATA%\Temp\aicoding-text-field\dc2fc797-64a0-45cb-8d62-beb807821053\text-field-content-811434ca-….txt` |
| Bytes | 12 757 |
| Lines | 371 (LF endings, UTF-8, no BOM, no trailing newline) |
| SHA-256 | `AA1D1D76ECAC883036303A1BE3B08F8C5FFD17FA0675251C5D837DC7A3FC91A7` |
| Vendored | 2026-12-19, Milestone 4 audit closure Step 0 |
| Vendored copy hash | identical, verified after the copy |

## Why this copy is believed to be the original

1. **Four independent submissions, one hash.** The same session directory holds four attachment files
   (`3ee1e31f…`, `811434ca…`, `ae38b2ca…`, `e86b1834…`). All four are byte-identical to each other, so the text
   did not drift between submissions.
2. **Attached to the first message of the project.** Line 1 of the session transcript
   (`.qoder\cache\projects\UAR-adec960d\conversation-history\dc2fc797\dc2fc797.jsonl`) is a `user` message
   whose `<attached_files>` block names `text-field-content-811434ca-…` — the file copied here — with the query
   `'pasted-text.txt'`. It is the project's opening instruction, not a later paraphrase.
3. **No competing draft.** Every other attachment file in the temp tree was hashed and inspected. The one other
   336-line document in the tree belongs to an unrelated project ("Hybrid Android Tester System"). Nothing in
   the tree is a revised or alternative UAR master plan.
4. **No copy existed in the repository.** A recursive search over every `.md`, `.txt` and `.rs` file outside
   `target/` found "Unified Application Runtime" only as a title in `README.md`, `src/lib.rs` and
   `src/cli/mod.rs` — never the specification itself.
5. **Its content matches what was built.** The eight regions of §3.E are the eight rows of
   `src/memory/region.rs`; the milestone list of §6 matches the delivered module order; the §7 rules (no
   unnecessary dependencies, no unsafe, tests per milestone) are observable in the crate. A reconstruction from
   memory would not have survived that comparison; this document did.

## Not vendored here, and worth knowing

The same temporary directory also holds three other project briefs that exist **only** as temp files and are
therefore one cleanup away from being lost:

- `text-field-content-da3e47bb-….txt` — Milestone 8 implementation brief.
- `text-field-content-c0bf096d-….txt` — UAR + DVR integration brief.
- `text-field-content-ffc03145-….txt` — Master architecture prompt for UAR + DVR.

They are downstream of the master plan, not part of it, and they were not vendored because this step's scope was
the authoritative specification alone. Vendoring them is a separate decision for the project owner.

## Rules this imposes

- `docs/UAR_MASTER_PLAN.md` is **read-only** in practice: no edit, no reformatting, no summary, no line-number
  drift. If it must be amended, the amendment is a new document approved by the owner, not a change to this one.
- Every audit or report that quotes the plan should cite it by section and line
  (`docs/UAR_MASTER_PLAN.md` §3.E L124, for example) so the claim can be checked against the file rather than
  against recollection.
- §7 rule 12 applies to this record as much as to any test: nothing above is asserted that was not verified on
  disk at the time of writing. Re-verify the hash before trusting it.

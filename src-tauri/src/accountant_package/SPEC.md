---
id: accountant-handoff
type: submodule-design
status: active
title: Accountant package assembly and validation
parent: rust-backend
depends-on: [sie-export, year-end-packages, workspace-defaults]
references: [security-privacy, system-architecture, prepare-only-tax, local-sqlite]
---

# Accountant package assembly and validation

## Responsibility

Assemble a reviewable handoff package from SIE, optional existing year-end artifacts,
an evidence index, and a hashed manifest. Validate a selected package without
importing its ledger data.

## Required package contract

`system-architecture` owns non-overwriting publication and verified identical
retries. A new package must not destroy an older handoff copy.

Provisional tax figures preserve the state, gaps, rules, and sources required by
`prepare-only-tax`. Packaging cannot promote them to completed preparation.
A package does not require professional review or replace the self-service handoff.

## Current boundary and gaps

The package contains `ledger.sie`, optional year-end JSON, the evidence index, and
manifest; it does not copy the retained receipt/document bytes. It is therefore
not a backup replacement. Package validation may append audit but does not merge
accounting records. Shared service edges are recorded in `rust-backend`.

Validation checks manifest version, workspace identity, manifest hash, listed-file
hashes, and canonical path confinement. It bounds the manifest to 1 MiB and each
hashed file to 50 MiB when validating an imported package.

A retry verifies the retained original against the manifest persisted by the
completed job, including workspace, fiscal year, path, and SHA-256 and length of
each listed entry. Replay streams against each recorded length, so the import
size cap does not invalidate older complete packages. Missing or modified
originals cannot be rebuilt from the current ledger under an old key.

External publication is accountant-specific: verify the internal package against
its expected manifest, copy only the manifest and listed entries into a private
same-parent staging directory, verify the staged manifest, lengths and hashes,
then atomically publish with macOS `renamex_np(RENAME_EXCL)` or Linux
`renameat2(RENAME_NOREPLACE)`. There is no replacing-rename/copy fallback. Other
platforms, unsupported kernels and filesystems fail closed for new publication.
A pre-existing destination (including an empty directory) is never removed or
modified. Only a real directory with exactly the listed regular files and the
same verified manifest and entry bytes may replay read-only; symlinks, extra
files, missing files and differing files are rejected. A late destination arrival
is subject to the same verification after the exclusive rename fails.

This guarantees atomic visibility/no replacement, not crash durability (no fsync
protocol) or protection against a hostile process concurrently swapping filesystem
components during verification. The destination parent is canonicalized, and the
stage is private; fully descriptor-relative, no-follow access is not implemented.
Normal failures clean up the private stage; process termination may leave a hidden
staging directory. Shared `paths.rs` directory publication is not changed.

Internal package directory identities still lack no-clobber guarantees. File
publication, job storage, and audit do not form one transaction. Those are a
separate #47 UUID/job-transaction slice; an external collision on a fresh request
may leave a completed internal package/job that can be retried elsewhere.

Nested SIE creation still honors saved export defaults.
`security-privacy` owns these gaps, and `local-sqlite` retains the transaction requirement.

A successful export is a local handoff, not proof an accountant accepted it or a
return was submitted.

---
id: sie-export
type: submodule-design
status: active
title: SIE ledger export
parent: rust-backend
depends-on: [workspace-defaults]
references: [security-privacy, system-architecture, accounting-ledger, local-sqlite]
---

# SIE ledger export

## Responsibility

Serialize a workspace fiscal year's ledger into a SIE type-4-style handoff artifact
with export metadata and a replay result. It does not import ledger entries or
submit figures to an authority.

## Required export contract

SIE content must represent the selected ledger scope and obey its declared format/encoding.

Newly rendered exports emit
`#RAR 0` from the selected fiscal year's real `fiscal_years.starts_on` and
`ends_on`, formatted as canonical `YYYYMMDD`. The fiscal row must belong to the
requested workspace; a deterministic year ID alone is not scope authority.
Stored bounds must be valid, canonical ISO `YYYY-MM-DD` dates in non-reversed
order. Empty, malformed, impossible or reversed dates fail closed, without a
calendar-year fallback. Thus an approved June 1–December 31 first year emits
`#RAR 0 20260601 20261231`; ordinary full-calendar years remain unchanged.
The date formatting does not change voucher dates, account amounts, fiscal
eligibility or ledger/rule/origin records. Public export input and summary DTOs
are unchanged.

Opening positions and method-specific entries follow `accounting-ledger`, not a
fictitious zero position for established businesses.

Each new export has a distinct file named by fiscal year and a generated job UUID.
The source queries use one SQLite read snapshot. The job and audit bind the
workspace, fiscal year, artifact identity, length and SHA-256 of the rendered
ledger projection. SIE does not select or apply a tax rule.

Retry with the same key and fiscal year verifies the retained workspace file
against that identity and digest. It does not reread or render the current
ledger. Missing, altered, or legacy files without a recorded digest cannot be
replayed or repaired under an old identity. They remain untouched; creating an
export from the current ledger requires a new request key.

External publication uses a staged copy of the verified bytes. It never replaces
an existing name. A byte-identical destination can be returned on retry; a
different file is left untouched and the same request can be retried to another
directory. External copy failure does not invalidate the verified workspace
original. The job and audit commit together after internal no-clobber publication.
A crash before commit can leave an unreferenced file; a later request does not
adopt it. This is not a cross-filesystem transaction or a power-loss recovery
guarantee.

## Current boundary and gaps

The exporter queries shared profiles/accounts/vouchers and uses workspace fiscal
helpers and shared destination selection. Voucher/detail queries select posted
entries in the requested year. Fiscal-helper calls can bootstrap missing defaults,
so new export is not guaranteed read-only with respect to SQLite.

Observed format choices (intent and acceptance unconfirmed): zero opening
balances, export-local voucher numbering, and `#FORMAT PC8` despite
writing UTF-8 string bytes. These are current implementation, not certification of
compatibility with every SIE consumer.

An observed account-balance risk remains unverified by execution: `load_sie_data`
sums journal lines before a LEFT JOIN whose year/status conditions do not filter
unmatched amounts. This may make closing balances include other years/statuses;
do not treat the query as a proven fiscal-year balance contract.

This contract applies to standalone SIE artifacts, not to the accountant package
that may embed one. Broader publication and audit gaps remain recorded in
`security-privacy` and `local-sqlite`.

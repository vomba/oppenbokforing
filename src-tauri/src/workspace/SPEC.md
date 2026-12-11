---
id: workspace-defaults
type: submodule-design
status: active
title: Workspace bootstrap and fiscal guards
parent: rust-backend
depends-on: [vat-returns, workspace-settings]
references: [accounting-ledger, tax-rules, security-privacy]
---

# Workspace bootstrap and fiscal guards

## Responsibility

Make an opened workspace usable by ensuring accounting defaults, VAT-code seeds,
and presentation settings. Supply fiscal-year identity and open-year guards to
posting and preparation services. Physical create/open/close orchestration belongs
to the command facade in `rust-backend`, not this directory alone.

## Boundary

Bootstrap seeds six BAS accounts, calendar-year fiscal years, and yearly invoice
sequences. `ensure_workspace_ready` uses the current UTC year. Fiscal-year lookup
may create a missing year and its defaults; callers must not assume every helper
with a lookup-like name is read-only.

The module also supplies lexical path joins and explicit canonical containment
checks for workspace exports. A safe lexical join is not a substitute for canonical
containment; the broader security requirements live in `security-privacy`.
Cross-service calls and cycles are recorded by `rust-backend`.

Bootstrap's default year windows are calendar years. The bounded new-business
cash origin in `invoice-lifecycle` can configure/audit a still-empty 2026 first
year from the actual start to December 31; it cannot rewrite a posted year.
Date-based lookup validates the real stored span, not just the calendar-year ID.
Expense writers recheck date and open status in their transaction rather than
trust an earlier lookup. The seeded chart remains small. Bootstrap does not
establish a complete BAS catalog or the reviewed opening-position support required
by `accounting-ledger`.

Creating defaults for today's UTC year does not establish tax support for that
year. `tax-rules` governs applicability and validated year extension.

## Opt-in ownership adapter

The headless adapter reserves an inactive epoch or active generation before
opening a workspace and publishes metadata only with a prepared, owned session.
Closing revokes admission immediately and makes the controller available only
after accepted work, SQLx, and the ownership runtime have drained. A failed
activation does not install partial metadata; an explicit retry needs a fresh
inactive epoch. A failed create can leave an inactive directory on disk.

The Tauri command facade still uses legacy unowned pools. Do not treat this
adapter or its tests as desktop enforcement; production rollout also needs
owned dispatch for workspace commands and child jobs, restore handling, and
renderer fencing for stale successes and failures.

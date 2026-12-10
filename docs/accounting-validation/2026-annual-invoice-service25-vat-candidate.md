# Candidate: annual 2026 VAT preparation for domestic invoice-method services at 25%

**Evidence draft for #40. Not an approved preparation case.** This note does not
activate a rule, establish full VAT preparation, or change posting, approval,
filing, payment, or export behavior. It is not tax or professional advice.

## Proposed scope

One Swedish sole trader with a full calendar accounting year in 2026, effective
VAT registration, invoice-method accounting, annual VAT reporting, no EU trade,
and no deadline extension. Verify actual applicability of the annual regime;
do not infer it from the invoice, a profile default, or profit. The assumed
annual taxable base is within the SEK 1,000,000 limit for the bounded case.

The fixture contains one ordinary domestic taxable service completed and
invoiced in the ordinary time during 2026, in SEK at 25%, without advances or
prior payment. Every line has exact VAT in öre and the return figures are whole
kronor. No opening VAT positions, purchases, deductible input VAT, credits,
refunds, adjustments, other relevant activity or unresolved staging are included.
These are restrictions on this candidate, not statements about other cases.

Obtain explicit year-wide facts, including relevant activity outside this
workspace. A missing answer or an empty source list is not proof of zero.
For any future final approval, the annual period must have ended and year-wide
facts must be reconfirmed. Exclude cash preparation, shortened years, other VAT
rates and regimes, fractional or negative return amounts, NE and year-end closing.

## Primary excerpts

Retrieved directly on **2026-12-10**. The digests below identify the bytes read
on that date, not permanent content at these URLs. Only the relevant excerpts
are retained here; this is not review of the entire publications.

1. Skatteverket, [Fylla i momsdeklarationen](https://www.skatteverket.se/foretag/moms/deklareramoms/fyllaimomsdeklarationen.4.3a2a542410ab40a421c80004214.html), sections A, B, F and G.
   - Field 05: “Här redovisar du din momspliktiga försäljning av varor och tjänster inom Sverige exklusive moms.”
   - “Beloppen i fält 05–08 ska gälla samma redovisningsperiod som momsen i fält 10–12.”
   - Field 10 is “Utgående moms 25 %”. Field 48 records deductible input VAT.
   - Field 49: “Beloppet är summan av fälten 10, 11, 12, 30, 31, 32, 60, 61 och 62 minus beloppet i fält 48. Fält 49 ska du alltid fylla i.”
   - Retrieved HTML SHA-256: `01c593316d4ad4bbb53b566372c8a6e65b16645b96c17f8ae31c73dc5cadc053`.
2. Riksdagen, [Skatteförfarandeförordning (2011:1261), 22 kap. 1–2 §§](https://data.riksdagen.se/dokument/sfs-2011-1261.text).
   - Section 1 states that tax or fee amounts are entered in whole kronor “så att öretal faller bort”. Section 2 gives SEK as the ordinary currency.
   - Retrieved text SHA-256: `062f80cbd38d551125eb8bae9746ce852e678121d9d4e829beddcac1b73a0ab7`.

For invoice recognition, standard rate, annual taxable-base limit and the
annual no-EU deadline, see the [recognition dossier](2026-domestic-service25-exact.md)
and its stated limits. The [cash dossier](2026-cash-pdf-full.md) records the
later deadline retrieval; it does not extend this proposal to the cash method.
Recognition coverage does not validate the return.

## Candidate expected figures

Derive from the source facts rather than current Rust output: SEK 10,000 net ×
25% = SEK 2,500 output VAT; gross = SEK 12,500. With no deductions or other output
VAT, field 49 = SEK 2,500. A later receipt is not a second sale.

| Field | Candidate handoff (SEK) | Ledger amount (öre) |
|---|---:|---:|
| `05` taxable domestic sale excluding VAT | 10,000 | 1,000,000 |
| `10` output VAT at 25% | 2,500 | 250,000 |
| `48` deductible input VAT | Economic zero; blank/zero encoding not reviewed | 0 |
| `49` payable VAT | 2,500 | 250,000 |

Accounting period `2026`, filing year `2027`, candidate due date `2027-05-12`
under the stated annual/no-EU facts. Do not copy raw minor units into handoff
fields. This exact case does not settle per-field truncation, aggregation order,
negative amounts, field 48 encoding, invoice fractional-öre rounding, or other
form/version combinations.

## Before activation

1. Independently review source applicability and expected literal figures,
   including the annual regime and the filing representation. Do not use the
   existing implementation or golden fixtures as the independent authority.
2. Introduce a separate preparation evidence identity. Bind it and explicit
   year-wide facts to the applicable rules and exact reviewed VAT snapshot.
3. Establish a public-boundary negative regression: with an active rule and an
   unchanged reviewed draft but no approved preparation case, reject **new**
   approval. Preserve draft inspection and completed historical replay. Prove no
   change to boxes, revision, status, locks, ledger, audit or approval replay.
4. Exercise a positive case only after coverage review. Missing/contradictory
   answers, incompatible method/year/period/rules, unresolved activity and
   stale review must stay provisional. Verify competing approval and posting.
   Cash, year-end, and out-of-scope return approval must not become eligible.

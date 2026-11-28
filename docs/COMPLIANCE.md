# Interview compliance

**Status:** shipped
**Policy version:** `2026-08-19.v1`
**Agreement version:** `2026-08-19.v1`

SecondBrain can do things that are welcome in one interview and prohibited in
the next. Compliance is the layer that makes the product tell those apart
rather than treating account access as permission to do everything everywhere.

> This is product behaviour, not legal advice. Whether a particular use is
> permitted depends on the employer, the assessment platform, the contract, the
> jurisdiction and the other people in the room. SecondBrain cannot know any of
> those, and does not claim to.

---

## 1. Three authorities, not one

| Authority | Answers | Lives in |
|---|---|---|
| Authentication | Who is this, and may they open the product? | `src-tauri/src/auth` |
| Billing | What has this account paid for? | `src-tauri/src/billing` |
| **Compliance** | **What may this person do in _this_ interview?** | `src-tauri/src/compliance` |

They stay independent on purpose. A signed-in, fully paid-up account can be
sitting in an assessment where outside help is prohibited, and no entitlement
can tell you that.

---

## 2. Session types

Chosen before every interview, in the dialog that Start now opens.

| Mode | For | Generated answers |
|---|---|---|
| **Practice** | A mock interview or private preparation | Yes |
| **Training** | You answer out loud; SecondBrain listens | No — capturing yours is the point |
| **Verified AI Live** | A real interview where you have confirmed AI assistance is permitted | Only the capabilities you declare |
| **Restricted Live** | A real interview where that has not been established | No |

Practice and Training derive their capabilities from the mode: there is no
third party in either, so there is nobody whose permission could be missing.

The two live modes are declarations. **Verified AI Live names the situation, not
a verification** — SecondBrain records that you said AI assistance is permitted,
and checks that with nobody. Nothing in the product ever labels it otherwise.

---

## 3. Capabilities

Ten, deliberately not collapsed:

```text
transcription                   rag                    session_memory
live_answer                     coding_answer          screen_analysis
external_provider_processing
record_system_audio             record_microphone      record_screen
```

Two distinctions are worth spelling out, because the shorter version of this
list would lose them:

- **`record_system_audio` and `record_microphone` are different permissions.**
  One is somebody else's voice; the other is your own. Several jurisdictions
  treat those differently, and a single "recording" switch cannot say which was
  agreed to.
- **`screen_analysis` and `record_screen` are different permissions.** Looking
  at a screen and keeping a copy of it are not the same act.

---

## 4. How a decision is made

```text
signed in?
  AND feature switch on?
  AND entitlement covers it?
  AND local privacy setting permits it?
  AND (mode grants it OR session authorisation carries it OR a valid override)
  AND no hard guardrail blocks it
```

Every consumer asks `ComplianceGate` rather than reproducing that expression.
The decision itself is a pure function over resolved inputs, which is what lets
the entire permission matrix be proved offline —
`src-tauri/tests/acceptance_compliance.rs` needs no credentials and is not
`#[ignore]`d.

The order is fixed, and the first refusal wins, so the reason somebody is shown
is the one they can act on. Being told "your plan does not include this" when
the real problem is a switch in settings sends people to the wrong screen.

**Local privacy settings are authoritative.** Compliance can only ever subtract.
If `privacy.allow_screen_capture` is `false`, nothing — not a session
declaration, not the override — makes the screen readable.

---

## 5. Compliance Mode

On by default, on a fresh install and after migration. Previous use of the
product is never read as consent to anything.

### Who the administrator is

The Community Edition has no accounts and no administrator role: Compliance Mode
overrides that need an administrator are part of JBWhisper Pro.

### Who sees the compliance settings

The settings surface is offered to eligible accounts — administrator or verified
Lifetime — and to anybody whose enforcement is currently **off**.

The second half is not redundant. Somebody whose administrator turned
enforcement off is not eligible to turn it off, and gating the surface on
eligibility alone would leave them no way to turn it back **on**. Re-enabling is
meant to be the easy direction.

Everybody else sees nothing there, because there is nothing they can do. Their
session mode is still chosen in the start dialog, which is not gated. Hiding the
panel is presentation: the backend refuses an ineligible acceptance whether or
not it was ever drawn.

### Turning it off

Only an authenticated administrator, or an account with a **verified Lifetime
entitlement**, can enter the flow. "Verified" means the entitlement was fetched
from the billing service: an install with billing switched off has no verified
entitlement and therefore nobody eligible, which is deliberate — the alternative
would hand the override to every account on such an install.

The flow requires, in this order:

1. eligibility, resolved from the signed-in subject, the verified role and the
   entitlement — never from the request;
2. no interview, training capture or recording running;
3. all six acknowledgements, each ticked separately;
4. a typed name;
5. the agreement, rendered by the backend, its hash matching what was displayed;
6. a writable compliance store.

Then the acceptance is **persisted first and the mode changed second**. A
failure between the two would otherwise leave enforcement off with nothing
saying why or on whose authority.

### What OFF does and does not mean

It means: the product will stop applying its normal session-level
interview-policy restrictions for this account, because somebody eligible asked
it to and accepted responsibility.

It does **not** mean the interviewer approved AI, the employer approved AI, the
assessment platform approved AI, recording consent was obtained, third-party
rights were waived, or local law stopped applying.

The badge reads `Compliance OFF — User responsibility` or
`Compliance OFF — Admin on behalf`. Never `Verified`.

### Turning it back on

One button, whenever no session is running. The asymmetry is the design.
Re-enabling revokes the acceptance and keeps it: "accepted and later withdrawn"
and "never accepted" are different facts.

---

## 6. Hard guardrails

Active regardless of compliance state, and tested in
`src-tauri/tests/hard_guardrails.rs`:

- no proctoring bypass;
- no detection bypass;
- no falsified consent or verification record;
- no deletion of compliance history;
- **no recording from the override** — recording comes from an explicit
  per-source declaration or it does not happen;
- no mid-session mode change.

The repository is scanned for features whose *stated purpose* is evading a
control. It does not ban vocabulary: a transparent, always-on-top,
not-in-the-taskbar window is what a heads-up display is, and a test that flagged
those would be deleted within a month and protect nothing afterwards.

---

## 7. What is stored, and where

| Store | Holds |
|---|---|
| `config.toml`, per subject | mode, active acceptance id, contract version and hash, timestamps |
| `<data_dir>/compliance/<hash>.json` | immutable acceptances including the exact agreement text, plus recent audit events |
| Account service, `compliance_contract_acceptances` | the same acceptances, server-side |
| Outbound provenance | the decision one request went out under: session, capability, authorisation or acceptance id, policy version, reason |

The account-side copy answers what the local one cannot: what did this account
agree to *before it was reinstalled*, on *the other machine*, or on the laptop
that was thrown away. An acceptance is a statement about an account, and an
account outlives any installation.

It is a mirror, never an authority. The gate reads the local history, because a
compliance decision that needed a network round trip would fail closed during
an outage, mid-interview, for somebody whose entitlement is fine — the failure
mode the whole Lifetime design exists to avoid. A failed mirror is logged and
the acceptance stands.

The service takes the affected account from the verified bearer token; nothing
in a request body can name a different one. Its upload struct declares
`deny_unknown_fields`, and the desktop's payload is checked against that
struct's own source by a test, because the two ship separately and the failure
would otherwise be discovered by somebody halfway through accepting an
agreement.

Database constraints carry the same rules the application does, because that
table is the record of record: an acceptance missing any acknowledgement cannot
be stored, a half-revoked row cannot exist, an administrator action must name
the affected user, and a state row saying "enforcement off" must point at the
acceptance that turned it off. Deleting an acceptance a state row references is
`ON DELETE RESTRICT` — removing one would silently switch somebody's
enforcement back on and destroy the record explaining why it was off.

The history file is separate from `config.toml` because that file is rewritten
whole on every settings change, and an append-only record kept somewhere
routinely rewritten is not append-only. It is named by a hash of the subject, so
a directory listing does not disclose which accounts have used the machine.

An acceptance stores the agreement's exact bytes **and** its SHA-256, not just a
version string. A version is a promise that the text behind it never changed,
and that promise breaks on an ordinary mistake — edit the wording, forget the
constant. The stored snapshot is self-checking, so tampering is detectable
rather than merely unlikely.

**No interview content is stored in compliance records.** No transcript, no
prompt, no screenshot, no vault text. The audit event type has no free-text
field for any of it to end up in.

The compliance record travelling with an outbound request is local evidence for
the inspector. It never enters a request body — the provider has no use for an
authorisation id, and an acceptance id in a prompt is an account identifier in
somebody else's logs.

---

## 8. Release notes

**New:** Start now opens a short dialog asking what kind of session this is.
Practice and Training behave as before. A real interview asks what it may do,
and says plainly what it will not.

**Changed:** every existing installation is migrated to Compliance Mode **on**,
whatever was configured before. Having used the product is not consent, so
nothing is carried forward.

**Changed:** recording requires a per-source declaration that the other
participants agreed. A configuration with recording switched on will refuse to
start until that declaration is made for each source it asks for. It refuses
rather than quietly dropping sources: a recording missing the half you needed is
discovered after the conversation it was capturing is over.

**Removed:** wording in the answer prompt and its tests that framed concise,
natural answers as avoiding detection. The behaviour is unchanged and correct —
an answer that opens with "based on the provided context" wastes the listener's
first seconds — but it is a quality rule and now reads as one. An interviewer
who asks what they are talking to gets a straight answer.

---

## 9. Reading an incident afterwards

For any live capability, these are answerable from persisted state:

| Question | Where |
|---|---|
| Who asked for it? | `ComplianceEvent.actor` |
| Who is the user? | `ComplianceEvent.subject` |
| What mode was active? | `InterviewAuthorization.mode` |
| What permission allowed it? | `GateDecision.authorization_id` |
| Was Compliance Mode overridden? | `GateDecision.override_acceptance_id` |
| Under which agreement? | `ComplianceContractAcceptance.contract_version` + `contract_hash_sha256` |
| What still applied? | `HardGuardrail`, always |

---

## 10. Reference

- `.agent/compliance/FINDINGS.md` — the audit this implements
- `.agent/compliance/SPEC.md` — behaviour specification
- `.agent/compliance/COMPLIANCE_GATE.md` — the override contract
- `.agent/compliance/PHASE_IMPLEMENTATION.md` — delivery plan
- `.agent/compliance/COMPATIBILITY_LEDGER.md` — pre-change behaviour

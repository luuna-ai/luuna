# Just-in-time plan approval

`ProjectManifest.policy.max_approved_unstarted` limits the project's backlog of
approved plans awaiting **first implementation**, across all its repositories.
It is an optional integer from **1 through 4294967295**, not a writer concurrency
setting. When omitted, the effective limit is twice `max_implementers`, saturating
at 4294967295. For example, one writer permits two waiting approvals. Zero,
negative, fractional and out-of-range values are invalid.

Older manifests omit the field and keep their exact serialized shape and hash:
Rust defaults it to `None` and omits `None` on serialization. The JSON schema and
TypeScript contract make it optional. `ProjectPolicy::v1` retains this dynamic
default. Set an explicit value through the existing manifest confirmation flow;
there is no separate authority-setting endpoint.

## Durable accounting

A workflow consumes one slot when all of these hold:

* Its durable state is `approved`, or `paused` with an approval still attached.
* Its approval belongs to its bound plan, and that bound revision is still the
  latest revision of the plan. Superseded approvals do not count.
* It has never durably entered first implementation (`run.implementing`) and has
  no durable writer attempt.

The atomic `begin_implementation` transition releases the slot, **before** a
writer attempt or worktree need exist. A crash in that interval does not put the
workflow back in the backlog. Subsequent task attempts, interrupted-task
resumption, candidate repairs, validation retries and publication are not new
first implementations and do not consume approval slots. Cancellation and other
states outside the set above release a slot; pausing an unstarted approval does
not. Terminal approvals remain historical evidence, not admission reservations.
Restart accounting uses the same persisted runs, revisions, events and attempts,
not an in-memory driver count.

Admission counts the set and inserts the exact-hash approval, state transition
and approval event inside the **same SQLite immediate write transaction**.
Independent connections and simultaneous person/policy requests cannot race a
count followed by an unrelated write. Both approval routes use this transition;
a person's approval is not an override. Existing legacy storage-only workflows
without a registered project have no manifest setting; registered runtime
projects use their current confirmed manifest.

Lowering the cap, or opening a project already over the effective default, blocks
new approvals until the count falls below the limit. It never silently revokes
existing approvals or rewrites their hashes. The ordinary current-manifest gate
still applies when a manifest is revised; the cap introduces no exemption from
that gate and does not invalidate approvals merely because their backlog is now
over capacity. If older approvals can no longer start because their manifest or
code base is stale, cancel or supersede those workflows to release their slots;
raising the cap is not a substitute for refreshing stale plans.

## Deferral and retry

Capacity refusal leaves the workflow `plan_ready`, with **no approval**. Its
`plan.approval_deferred` event is committed in the admission transaction and
retains the requested provider/model and source of authority:

* A person request retains the exact requested revision/hash, approver and
  hands-off choice. A retry uses that human request only; it never upgrades it
  to standing-policy authority or follows a changed hash on the person's behalf.
* A policy request retains the plan identity and provider/model, **not** a grant
  of authority. Every retry judges the latest plan against the currently
  applicable standing policy and current ticket, manifest and baseline bindings.
  Policy acknowledgement and authorship requirements are unchanged. No applicable
  policy means no automatic approval. Intent content alone grants nothing.

The runtime resumes this queue on startup and reconsiders it once per second,
including when a first implementation, cancellation or supersession frees a slot.
Requests are considered in first-deferred-event timestamp order, with run ID as
an unambiguous tie breaker. Repeated capacity refusal does not reset queue order
or append duplicate identical requests. Ineligible requests do not block later
ones. If an authorization gate no longer passes, a
`plan.approval_deferred_stopped` event asks the owner to inspect the current plan
and policy and request approval again. This differs from a capacity wait.

Approval rechecks current ticket/manifest binding and the code base selected by
`current_base` (including `store_base` handling of store-only commits), so store
bookkeeping alone does not stale a plan, but a genuinely changed code base does.
A stale human hash is never rewritten. Hands-off settings are committed with the
approval, closing the crash window between approving and starting its driver;
existing driver deduplication and restart recovery continue to apply.

### API and client behavior

* Person approval: HTTP **409**, reason prefixed **`approval_capacity:`**, explains
  that the unapproved request is queued and will retry automatically. No second
  owner interruption or manual retry is needed solely for capacity.
* Policy approval: HTTP **200**, `approved: false`, **`deferred: true`**, and no
  failing policy rules. Successful approval remains HTTP 201. An actual rule
  failure has `deferred: false` and the existing `failing` rule names.
* Existing approval and hands-off events remain exact-hash evidence. A deferred
  event is explicitly not an approval.

This is admission control only. Writer concurrency, repository worktree exclusion,
repair priority, candidate identity, checks, independent review, publication
policy, human merge authority, sandbox and trust rules are unchanged.

# Workflow budgets versus scouting

`autonomy.json` shows an explicit one-hour workflow timeout. Omit
`plan_timeout_seconds` to size workflows from baseline durations instead.
The desktop template intentionally omits it to retain automatic sizing.

Both manual scouting and steward scouting resolve the current project autonomy
setting when proposing a plan. Scouting's timeout, dollars and scout count only
limit scouting; they never determine workflow budgets. Plan settings never
increase scout execution limits.

Automatic timeout is `min(86400, max(3600, 1800 + 3 * baseline_seconds))`.
Baseline seconds are the sum, over the ticket's repositories, of each latest
passing completed baseline's positive wall-clock duration, rounded up to seconds.
This reserves three validation passes (initial plus two repairs), and 30 minutes
for implementation and review. A 600-second baseline therefore gets 3600 seconds,
not 600. The domain's one-day ceiling can truncate this allowance. Explicit
`plan_timeout_seconds` values (1–86400) override automatic sizing, even if smaller.
Absent, unfinished, failed, interrupted, malformed, zero or backwards timing
contributes zero; with no usable timing the timeout is one hour. This is sizing,
not baseline authorization: the ordinary baseline gate still applies.

`plan_cost_usd` defaults to $1 (valid range $0.000001–$1000), and
`plan_attempts` defaults to 3 (valid range 1–10). Before plan creation and hashing,
cost and attempts are capped at the current standing policy's maxima. Dollars
are rounded to integer microdollars exactly as in policy evaluation. A policy
that cannot allow even one microdollar or one attempt prevents proposal; the
runtime does not increase its authority. There is no policy timeout field.
Without a standing policy, project values/defaults apply, and a person must
approve the plan. Restrictive policy ceilings can mean insufficient money or
attempts for the estimated workload: the plan may stop and require re-planning;
the steward never rewrites settings or policy to obtain more capacity. Other
policy rules, exact-hash approval, validation, independent review and publication
gates are unchanged.

All three fields are optional. Old persisted settings omit them, retain their
original serialized form and hash, and acquire the above defaults only at plan
resolution. Explicit values participate in the setting's hash. Changes still
require human acknowledgement. Scouting requests/documents gain no budget inputs;
existing document readability and the `scouting:<id>` plan idempotency key remain
unchanged. Replaying an already-created plan does not resize that plan.

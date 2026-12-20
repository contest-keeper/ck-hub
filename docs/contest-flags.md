# What the contest flags mean, and what they do not prove

**In short:** a flag is a reason for a person to look, never a verdict.
The Hub sees only what the sticks report and what the
judge shows. Each flag appears on the contest page and in the jury report (HTML, CSV and JSON).

Handle flags (from the sticks' login and submission events and the judge's list of submitters):

| Flag | It means | It does not prove |
|---|---|---|
| `handle_not_on_any_stick` | The judge shows a submission by a handle that no stick in the contest logged in as or submitted from. Listed under "Submissions not from a stick". | Cheating. The contestant may have used a stick whose report never arrived, or a second account of their own. |
| `second_handle` | A stick logged in or submitted as a handle other than the first one it was bound to. | That two people used it. A mistyped login, or a contestant who switched account, looks the same. |
| `handle_on_two_sticks` | The same bound handle is on two sticks of the contest. | Which stick was the real one. It may be a swap, a replacement stick, or two people on one account. |
| `bound_handle_submits_elsewhere` | The judge shows submissions by the bound handle with no matching stick report. | That they came from another device. The stick may have been offline or lost the report. |
| `no_login` | The stick sent heartbeats during the contest but reported no login. | That nobody used it. The login may have happened outside the contest's window or the event was lost. |

The first handle a stick logs in with or submits as during the contest window becomes its bound handle and is
never changed by a later login. A stick that reported neither has no bound handle, so the handle flags that need
one cannot be raised for it.

Scope notes shown on the contest page:

- On a public Codeforces round the judge lists the whole world, so `handle_not_on_any_stick` is raised only for
  handles that were seen on a stick in an earlier contest of the organisation. The page says so ("Public round: only
  handles seen on a stick in this or an earlier contest are checked"). Private contests, gyms and VJudge contests
  check every submitter.
- When two contests of the organisation share one judge round with overlapping windows, the Hub cannot tell whose
  submitters they are, so unknown handles are listed without a flag.
- "The judge refused" means the Hub could not read the participants, so the checks that need the judge's list are
  not made. Flags taken from the sticks' own events (for example `second_handle`) still appear. No flag is not the
  same as nobody being flagged.
- Kilonova and other judges the Hub cannot read show only what the sticks saw.

Stick flags (`network_change`, `fingerprint_change`, `lost_events`, `queue_full`, `fallback`, `reboot`,
`boot_churn`) describe the stick's own behaviour. Each one can have an innocent cause, such as a venue Wi-Fi change
or a power loss, and none of them says anything about who was typing.

The optional names CSV (`handle,name[,team]`, uploaded by an admin on the contest card) only puts a name next to a
handle on the contest page and in the report. The organiser types it, so it is self-declared: it proves nothing
about who used a handle, and no flag depends on it. A name that starts with `=`, `+`, `-` or `@` is shown with a
leading apostrophe in the CSV report so a spreadsheet does not run it. The names are deleted with the contest.

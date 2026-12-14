# What to build

Keep building nanoanalyzer for people and agents reviewing many revisions of Rust code.
A checkout answers questions about one tree. A reviewer needs to compare a proposed edit
with its base and with other branches, often before any of them build. On 32 revisions
of reth, 45,368 file visits needed only 1,611 distinct parses. That advantage grows with
the number of branches that share code.

## Make the edit the starting point

Keep item diffs, history and budgeted context together. For each changed signature, show
a caller that needs attention, the path to a relevant test and the evidence for each step.
Keep unresolved calls visible. Measure whether an agent finds the failing test or edits
the right caller within a fixed token budget. Counting names rewards long lists.

Use swarm collisions to rank review work. Of 637 flagged branch pairs, only 172 had a git
conflict. Show same-item edits first and let reviewers expand container matches. Keep
semver warnings beside the diff, but leave release decisions to a build. Stop short of
implementing type inference or a second macro expander to improve one more benchmark.

## What a build can prove

Deferred: nanorust is not changed for nanoanalyzer, so this section is a record, not a plan.

Try a narrow nanorust export from CI builds that already run. Start with one workspace.
Record the build inputs, test roots, function identities, content hashes, source spans
and resolved calls between concrete instances. Separate identity from content so two
identical bodies can have different callers. Compare both builds and walk back from
changed or removed instances through both graphs. Reuse the same explanation in review.

Call this build-specific impact. A hash can tell us that a compiled body changed.
Reachability cannot tell us whether a test takes a branch. A test that launches
ripgrep can exercise a changed function without a call edge to the binary. Dynamic
dispatch, generated inputs and external files also leave gaps. If a target, feature set,
toolchain or dependency differs, invalidate the affected records. Run the wider suite
where evidence is missing. Never use a nearby build to skip tests.

Run the selector beside full CI before allowing skips. Compare missed failures and
total runner minutes, including export and storage, against static selection and per-test
coverage. On ripgrep, collecting coverage cost 76 seconds per revision for four more
percentage points of suite time saved. If the export cannot pay for itself across runs
without missing failures, keep the build data for explanations and drop CI narrowing.

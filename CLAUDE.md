# CLAUDE.md

Guidance for Claude Code when working in this repository.

## Git branch naming

Every branch name is `<flavor>/<short-description>`.

- **`<flavor>`** is the *arr personality the change is about, in lowercase:
  `sonarr`, `radarr`, `prowlarr` or `lidarr`.
  When a change is not specific to one personality, use `core` (shared crates
  such as `unarr-core`, `unarr-api` plumbing, `unarr-import`, `unarrd`,
  build, CI, Docker, docs that cover all personalities).
- **`<short-description>`** says what the branch does: lowercase words joined
  by hyphens, a few words. Generic words such as `fix`, `update` or `wip`
  are not enough on their own.
- Never put `claude` (or any other tool or agent name) in a branch name.

Examples:

| Branch                         | Verdict                                       |
|--------------------------------|-----------------------------------------------|
| `sonarr/episode-file-rename`   | ok                                            |
| `radarr/movie-lookup-endpoint` | ok                                            |
| `lidarr/import-lidarr-db`      | ok                                            |
| `prowlarr/cardigann-engine`    | ok                                            |
| `core/signalr-reconnect`       | ok                                            |
| `fix-rename`                   | wrong: no flavor prefix                       |
| `sonarr/fix`                   | wrong: description says nothing               |
| `Sonarr/Episode_Rename`        | wrong: not lowercase, underscores             |
| `claude/friendly-rubin`        | wrong: tool name instead of flavor, no meaning |

If a change touches more than one personality, prefer splitting it into one
branch per flavor; if it cannot be split, use `core/`.

## Merging a branch

To merge a branch means to open a pull request for it into `main` and
merge that pull request on GitHub, with a merge commit. Never merge it
locally and push `main`: GitHub deletes a pull request's head branch when
the pull request is merged, and only then. Do not ask whether to delete
merged branches, and do not delete them yourself.

## Changes that need no checks

A branch that changes only text that nothing builds, tests or runs needs
neither `make ui && make check` nor a green CI: open the PR and report
without waiting for either. Such text is Markdown documentation (`README.md`,
`ROADMAP.md`, `CHANGELOG.md`, `CLAUDE.md`, `docs/` and its images, the
`README.md` files elsewhere), `LICENSE`, `.github/FUNDING.yml`, the issue
forms in `.github/ISSUE_TEMPLATE/`, issue and pull request text. CI does
not start for such a change (`paths` in `.github/workflows/ci.yml`; keep
the two lists in step).

Anything else needs them: code, scripts, tests and their fixtures and
goldens (their Markdown included), `upstream/` (its Markdown included),
`docs/originals-comparison.md` (a script's test reads it), the
`Makefile`, the `Dockerfile`, `Cargo.*`, `deny.toml` and the rest of
`.github/`. When in doubt, it needs them.

## Disk space in a cloud session

A cloud session has a fixed disk allowance, and `make check` needs room:
the Radarr replay (`crates/unarr-api/tests/contract_radarr.rs`) asserts 9 GB
free in the temporary directory, because the goldens' releases need it,
and fails without it. `target/` alone reaches 16 GB, 6 of them the
incremental cache. So, in every session that builds:

- Build without the incremental cache: `export CARGO_INCREMENTAL=0` before
  the first `cargo` or `make`.
- Before `make check`, and after a long build, look at the room left
  (`df -h --output=avail /tmp`) and at what takes it
  (`du -sh target .cache`). Under 12 GB free, make room first.
- Make room by deleting what can be rebuilt: `target/debug/incremental`,
  `cargo clean --release` once a release measurement is done, and in
  `.cache` the originals, scaled fixtures and comparison runs the step no
  longer needs. Never delete a backup the step still needs: it cannot be
  rebuilt.
- When a test fails for want of space, make room and run it again once;
  do not retry it as it is.

## Developing a plan in steps

A plan in steps (a phase work order `docs/phase-*.md` with its milestones,
or an issue with a checklist) is developed as follows, unless the user says
otherwise for that plan.

1. **The plan lives on GitHub.** One checklist item per step in the issue,
   or in a `docs/phase-*.md` the issue links. A plan that exists only in a
   chat is copied there first: a new session cannot read a claude.ai
   conversation.
2. **The main conversation runs on Opus 5.5 at high effort and only
   coordinates.** It hands each step off, reviews it, updates the issue and reports to the user. It
   writes no step's code.
3. **Each step is developed in a new session on Opus** (`create_session`,
   this repository). Its handoff prompt is all it knows: the issue and the
   step, the scope and exit criteria, the main session's id, and the branch
   name as `outcome_branch`, named as above (without it the session gets a
   branch this file forbids). A step split over several flavors gets one
   session per branch. The session opens a PR into `main` for its branch
   (this counts as the user asking for it), waits for CI to be green (unless
   it needs no checks, see above), never
   merges, and ends by sending the main session a report: branch, PR, CI,
   what it did not do.
4. **Effort** of a step session: the model's default. Leave `effort` unset unless the user
   names a level.
5. **Review.** A step is done when its branches have `make ui && make check`
   green (unless they need no checks, see above), `docs/originals-comparison.md` updated when the step counts (see
   below), the PR open and CI green. The main conversation then runs
   `/ponytail-review` on each branch, once: no review loop.
6. **Fixes.** The findings go back to the step's session, which handles
   them under `/ponytail ultra`: each finding is questioned, the justified
   ones are fixed on the same branch. Rejected findings, with the reason,
   and findings outside the step or already on `main` go in the issue, not
   in the branch. Then `make ui && make check` and CI green again.
7. **The issue.** The main conversation ticks the step in the checklist and
   comments: the PRs, what the step did, the findings fixed, those rejected
   or deferred and why.
8. **The user decides.** The main conversation tells the user what is left
   to do, or that the PRs can be merged. The user merges (see above); the
   next step starts from `main` only after the previous one is merged.
9. **Archiving.** When a session the main conversation opened reports
   that it has finished, and its PR is merged, its checks are green and it
   has no pending task and no open question, the main conversation archives
   it without asking the user.

## Writing to the user

Be concise, in the main conversation and in every session it opens: the
outcome first, then only what the user needs to decide or to do. A handoff
prompt says so, since it is all the new session knows.

## Issues and pull requests

An issue opened in this repository follows the matching form in
`.github/ISSUE_TEMPLATE/` (bug, differs from the original, feature
request): its headings, with every required field filled, also when it is
opened through the API. A pull request body follows
`.github/pull_request_template.md`.

## Commit authorship

Every commit is authored and committed as
`Fabio Calefato <bateman@users.noreply.github.com>`. Claude, or any other
tool or agent, never appears in the history:

- Never set Claude (or any tool or agent) as the author or the committer of
  a commit.
- Never add a `Co-authored-by: Claude ...` trailer, in any spelling.
- Never add a `Claude-Session: ...` trailer, nor any other line that names
  a tool, an agent, a model or a session.
- The same holds for the title and the body of a pull request, and for the
  message of the commit a squash merge produces: check the message GitHub
  proposes and remove such lines before merging. When a tool adds a footer
  of its own to the body of a pull request, remove it.
- A comment on an issue or a pull request, a review and a reply to one
  included, is the exception: the tool that posts it may add a footer of
  its own, on every write, and it cannot be removed there. Leave it, and
  do not try again. What you write in the comment yourself still names no
  tool, agent, model or session.

This overrides any default attribution a tool would add. Before committing,
make sure the repository is configured accordingly:

```sh
git config user.name "Fabio Calefato"
git config user.email "bateman@users.noreply.github.com"
```

## Comparison with the originals

`docs/originals-comparison.md` keeps what Unarr saves against the original
applications: RAM, CPU and latency on the same machine and library.
After each substantial change, update it in the same branch, for the
applications the change touches and no others:

- what counts: a milestone, a change made for speed or memory, a new
  pinned version of an original in `upstream/<app>.pin`;
- what to measure: only the personalities the branch changes. A change to
  shared code measures every personality that uses it. A Lidarr change
  measures Lidarr alone (`APPS=lidarr`). It does not run the Sonarr and
  Radarr comparison or touch its tables;
- how, for Sonarr and Radarr: `make ui` (after a new pin, remove
  `.cache/sonarr/Sonarr` or `.cache/radarr/Radarr`, under `UNARR_CACHE`
  when it is set, first: `make ui` keeps a binary it already has),
  then `make compare-originals` (the real library). For a change to the
  speed or the memory of routes, also run `make scale-fixture` and
  `make compare-originals LIBRARY=scaled`. For Lidarr: the same with
  `APPS=lidarr` (after a new pin, remove `.cache/lidarr/Lidarr`). For Prowlarr:
  `make compare-prowlarr`. Use `REPEAT=3` or more when the
  numbers will be cited outside the repository; a single run is enough
  otherwise;
- what to write: replace that library's tables with the tables of
  `.cache/compare/<library>/report.md` (`<library>-lidarr` for Lidarr),
  as the script writes them; add a
  row to the History table; and update the list of routes where Unarr is
  slower than the original. A run the script flags as not settled is not
  written: run it again with a higher `--warmup`, or leave the tables as
  they are.

# stressr server mode

`stressr serve` runs stressr as a shared service instead of on someone's machine. People open a web
dashboard, pick a scenario and run it; results are kept in one place; and a pipeline can run the same
scenarios and fail a release when latency gets worse than a baseline.

## Goals

- Nobody has to run a load test from a laptop. One always-on machine, container or VM does it.
- Everything the desktop app and CLI show is available in a browser: live progress, the report, history,
  comparison.
- A regression gate for CI: compare a run with the last good one and exit non-zero when it is worse.
- Safe by default: it refuses to listen on a network address without a token, and it can be limited to a list
  of allowed target hosts.
- Small to operate: one binary, one data folder, no database, no external services.

## Non-goals (for now)

- No user accounts, roles or single sign-on. One shared token. Put a reverse proxy in front if you need more.
- No distributed runs from the server. Use `--shard` and `merge` for that.
- No custom JavaScript hooks or payload files in uploaded scenarios (they read the server's disk).
- Not a metrics store. It keeps run results, not time series of your system under test.

## Shape

```
stressr serve --data-dir ./data --listen 0.0.0.0:7070 --token $STRESSR_TOKEN
```

```
browser / curl / CI ──HTTP──> stressr serve
                                ├─ API (JSON)           routes in api.rs
                                ├─ dashboard            one embedded page, no build step
                                ├─ run manager          runs scenarios with the engine, one thread per run
                                ├─ scheduler            starts runs on an interval
                                └─ data folder
                                     scenarios/<name>.yml
                                     runs/<id>.json        meta + full mergeable result
                                     baselines.json        scenario -> run id
                                     schedules.json
```

The engine is unchanged. The server calls `run_script_result` with a progress callback and a cancel flag, which
is exactly how the desktop app runs tests.

## Data

- **Scenario**: a YAML file, named with letters, digits, `.`, `_`, `-` (max 64). Validated on upload with the
  same parser as the CLI; hooks, payload files and file uploads are refused.
- **Run**: `runs/<id>.json` holds the metadata and the complete `RunResult`, so any run can be compared or
  merged later. `id` is the start time in milliseconds.
- **Baseline**: per scenario, one run id the team treats as good. Marking a new baseline is explicit.
- **Retention**: `--keep-runs N` (default 500) removes the oldest finished runs.

## API

All JSON. All routes except the dashboard page and `/api/health` need `Authorization: Bearer <token>` when a
token is set.

| Method | Path | Does |
| --- | --- | --- |
| GET | `/api/health` | version, whether a token is required, active runs |
| GET | `/api/scenarios` | names, target, duration, baseline run, last run |
| GET/PUT/DELETE | `/api/scenarios/{name}` | read, create or replace (validated), delete |
| PUT | `/api/scenarios/{name}/baseline` | body `{"run":"<id>"}` |
| POST | `/api/runs` | body `{"scenario","environment?","target?"}` starts a run, returns `{"id"}` |
| GET | `/api/runs?scenario=&limit=` | run list, newest first |
| GET | `/api/runs/{id}` | meta, live progress and samples while running, full report when done |
| POST | `/api/runs/{id}/stop` | stop early |
| DELETE | `/api/runs/{id}` | delete |
| GET | `/api/runs/{id}/result` | the raw `RunResult` (feed it to `stressr merge` / `compare`) |
| GET | `/api/compare?base=&run=&max_p99_pct=&max_error_pts=` | comparison with verdict; `base` defaults to the scenario baseline |
| GET/POST/DELETE | `/api/schedules` | list, create `{"scenario","every":"6h"}`, delete by id |

Errors are `{"error": "..."}` with a normal status code. A run request returns 409 when the server is already
running its maximum number of runs (`--max-concurrent`, default 1: two load tests on one machine distort each
other).

## Comparison and the CI gate

`engine::compare` takes two reports and limits and returns rows (requests, throughput, error rate, p50, p90,
p99, p99.9, max, and p99 per request), each with the change and whether it breached a limit.

Limits (all optional): `max_p99_pct` (p99 may grow by at most this many percent), `max_p50_pct`,
`max_error_pts` (error rate may grow by at most this many percentage points), `max_throughput_drop_pct` (throughput
may fall by at most this many percent).

The same code is behind the command line:

```
stressr compare baseline.json candidate.json --max-p99-pct 20 --max-error-pts 1
```

The API takes the same limits as `max_p99_pct`, `max_p50_pct`, `max_error_pts` and `max_throughput_drop_pct`.

Exit codes: 0 within limits, 1 a limit was breached, 2 could not compare. In a pipeline:

```
stressr run scenario.yml --json candidate.json -q
stressr compare baseline.json candidate.json --max-p99-pct 20
```

## Safety

- Binding to anything other than loopback requires a token; the server refuses to start otherwise.
- Token comparison is constant time. The token is never logged and never in the page.
- `--allow-target host` (repeatable) limits which hosts runs may hit. The scenario's `config.target` and any
  `target` override must match. Requests with absolute URLs to other hosts inside a scenario are refused at
  upload time for the same reason, and so is a URL that starts with a template (`{{ ... }}`), which cannot be
  checked. Limit: the check is on the address as written. A target that redirects elsewhere is still followed.
- Uploaded scenarios cannot read the server's files (no hooks, no payload files, no file uploads).
- The dashboard builds every page with `textContent`, so scenario names and error text from a target cannot
  inject markup.
- Request bodies are capped (1 MiB).
- Honest limit: the token is shared and travels as a header. Use HTTPS in front of it on a real network.

## Scheduling

`{"scenario": "checkout", "every": "6h"}` starts that scenario on an interval (minimum 1 minute), as long as the
server is running and no other run is active; a missed slot is skipped, not queued. Scheduled runs are marked
`trigger: schedule`. Schedules survive restarts.

## Dashboard

One embedded page, plain JavaScript, no build step and no external requests.

- **Home**: scenarios with their last result and a Run button; recent runs.
- **Scenario**: YAML editor with Validate and Save, run history, a p99 trend across runs, baseline, schedule.
- **Run**: live progress and charts, then the verdict, latency, status codes, failure causes, per-request table.
- **Compare**: any two runs, or a run against the baseline, with the same colouring as the desktop app.

## Testing plan

- Unit tests for comparison (better, worse, new errors, limits) and for store and scenario name checks.
- Integration test that starts the server on a random port, uploads a scenario aimed at an in-process target,
  runs it, polls to completion, compares to a baseline and checks auth, allow-list and concurrency refusals.
- Linux run and a screenshot pass on the dashboard.

# stressr

Open-model HTTP load testing in Rust.

```
crates/   metrics, engine, script (scenario parser), server, CLI, ui (desktop app)
```

Licensed under Apache-2.0 (see `LICENSE`).

stressr is free and maintained in spare time. If it is useful to you, you can [sponsor the project](https://github.com/sponsors/Lierrmm) (see [SPONSORS.md](SPONSORS.md)).

## Quick start

```powershell
cargo build --release
# terminal 1
./target/release/stressr bench-server --port 8787
# terminal 2
./target/release/stressr run http://127.0.0.1:8787/ --rate 5000 --duration 10
```

`latency (corrected)` is measured from the intended send time (no coordinated omission);
`latency (service)` from the actual send. A large gap means something is saturated.

## Scenario files

stressr reads YAML scenario files (`config`, `phases`, `scenarios`, `flow`, `capture`, `expect`).
Check a file without running it:

```powershell
./target/release/stressr validate examples/basic.yml
```

The parser is strict: unknown fields are errors with line numbers, and options that are not
implemented yet are rejected by name instead of being ignored, so a script never silently runs
a different test than the one you wrote.

**Supported:** phases (`arrivalRate`, `rampTo`, `arrivalCount`, `pause`), `get/post/put/patch/delete/head`,
`headers`, `qs`, `json`/`body`/`form`, `think`, `loop` + `count`, `capture` (`json`, `header`, `regex`),
`expect` (`statusCode`, `contentType`, `hasProperty`, `equals`), `variables`, `payload`, `defaults.headers`,
`http.timeout`, `ensure` (latency thresholds, `maxErrorRate`), `{{ var }}` templates (warns on undefined variables).

**Not yet:** looping over a list (`loop.over`), `parallel` and conditional steps, built-in auth helpers, and protocols
other than HTTP (WebSocket, gRPC). Custom logic is possible today with [JavaScript hooks](#javascript-hooks).

## Running scenarios

```powershell
./target/release/stressr bench-server --port 8787          # demo server (separate terminal)
./target/release/stressr run examples/local.yml            # run a scenario file
./target/release/stressr run examples/local.yml --json report.json
./target/release/stressr run examples/basic.yml --target https://staging.example.com
```

Exit codes: `0` all `ensure` checks passed, `1` an `ensure` check failed, `2` could not run (bad file, unreadable payload, ...).
Live progress (arrivals, req/s, in-flight, failures, approximate p99) goes to stderr: rewritten in place on a
terminal, one line every 5 seconds otherwise. `-q` turns it off. The report stays on stdout.
Other options: `--max-in-flight` (concurrent requests, default 1024), `--seed` (reproducible scenario/variable choice).
`stressr run <http(s)://url> --rate N --duration S` is still available for a quick single-endpoint test (plain GET).

How a run works:

- Each **arrival** starts one virtual user that runs one scenario (chosen by `weight`) top to bottom.
- Latency is measured from the **intended** start (arrival time, or the end of the previous response/think time),
  so queueing behind a slow target or a saturated generator is included. `ensure` thresholds use this number.
- A request is **failed** on a transport error or timeout, a failed `expect`, or, when it has no `statusCode`
  expectation, a status of 400 or above. `maxErrorRate` is failed requests / all requests.
- A transport error or a `strict` capture that finds nothing **aborts** that user's remaining flow. A failed `expect` does not.
- Think time is not counted as latency. See "Cookies, redirects and HTTP/2" below for what a request does on the wire.
- Query parameters are sent in alphabetical order. Payload CSV: quoted fields cannot span lines.
- Helpers in templates: `$uuid`, `$timestamp`, `$randomNumber(min, max)`, `$randomString(length)`.
- HTTPS uses rustls with the bundled Mozilla root certificates.

## Running on several machines

One run can be split across agents, then combined. Every agent runs the *same* schedule and takes every
Nth arrival, so together they run exactly what a single machine would, with the same timeline and the
same scenario/variable choices (the seed is shared).

```powershell
# on each of 3 machines, same file, same start time (UTC ISO 8601 or unix epoch seconds):
stressr run test.yml --shard 1/3 --start-at 2026-12-11T14:30:00Z --json shard1.json   # 2/3 and 3/3 elsewhere

# collect the files, then:
stressr merge shard1.json shard2.json shard3.json --json merged.json
```

- Result files hold the raw histograms, so merged percentiles are exact (not averages of percentiles).
- `ensure` is evaluated on the **merged** data. A shard's own exit code covers only its slice.
- `merge` refuses (exit 2) to give a verdict if a shard is missing, a shard appears twice, shard counts differ,
  or the `ensure` settings differ. `--allow-incomplete` overrides the missing-shard check.
- `--max-in-flight` is per agent. Agent clocks must be synchronised (NTP); a start time more than 5 seconds
  in the past is an error, and clock skew only shifts when an agent starts, not the latencies it measures.
- `sequence` payload rows follow the global arrival index, so they are consistent across shards.

## Cookies, redirects and HTTP/2

Options under `config.http` (all optional):

```yaml
config:
  http:
    timeout: 10s        # covers the whole request, redirects included
    followRedirect: true # default; set false to stop at the first 3xx
    maxRedirects: 10     # default; more than this fails the request (max 50)
    cookies: true        # default; one cookie jar per virtual user
    http2: false         # default; true offers HTTP/2 on https:// connections
```

- **Cookies:** each virtual user has its own jar, so a login by one user never leaks to another. Host-only and
  domain cookies, `Path`, `Secure`, `Max-Age` and `Expires` (including deletion) are honoured. There is no
  public-suffix list. A request can also send cookies with `cookie: { name: value }`.
- **Redirects:** 301, 302, 303, 307 and 308 are followed. As in browsers, 303 (and 301/302 after a POST) becomes a
  GET without a body; 307/308 repeat the request as it was. `Authorization` and an explicit `Cookie` header are
  dropped when the redirect changes origin. A followed chain counts as one request: its latency runs from the
  intended start to the final response, and the status is the final one. Per request, `followRedirect: false`
  overrides the global setting.
- **HTTP/2:** off unless `http2: true`. It is negotiated through ALPN, so plain `http://` stays on HTTP/1.1.
  HTTP/2 multiplexes requests over few connections, so results differ from HTTP/1.1 with many connections. It has
  only been exercised against one real server, with no local test, so treat it as experimental.

## Importing a browser recording (HAR)

Record a session in your browser (dev tools, Network tab, "Save all as HAR with content"), then:

```powershell
stressr import-har session.har -o session.yml --rate 5 --duration 120
stressr validate session.yml
stressr run session.yml
```

The result is a starting point, not a perfect replay. By default it drops static assets (images, scripts, styles,
fonts), requests to other sites (analytics, ads), preflight `OPTIONS` calls, and the follow-up request of every
redirect (stressr follows redirects itself). It removes noisy headers (`Cookie`, `Host`, `Accept-Encoding`, `sec-*`,
cache validators) and turns JSON and form bodies into `json:` and `form:`. Every skip is reported on stderr.

- `--target <url>` runs the same recording against another base URL, such as staging.
- `--think` turns the pauses in the recording into `think` steps (capped by `--max-think`).
- `--keep-assets` and `--keep-third-party` keep what is dropped by default. "Other sites" is decided by the last two
  host labels, so `api.shop.com` counts as part of `www.shop.com`; there is no public-suffix list.
- Recorded `Authorization` headers are kept, because the replay needs them, and flagged: the output file then
  contains that credential. Cookies are not copied, so record the login as part of the session.
- Anything containing `{{` is skipped with a note, since stressr would read it as a template. Multipart uploads are
  skipped too: add a `formData` step by hand.
- Ids, tokens and search terms from the recording stay hard-coded. Use `capture`, `variables` and `payload` to vary them.

## JavaScript hooks

For logic a scenario file cannot express (signing a request, deriving a token, custom checks), point
`config.hooks` at a JavaScript file and call its exported functions by name:

```yaml
config:
  hooks: ./hooks.js          # path is relative to the scenario file
scenarios:
  - setup: startUser         # runs once per virtual user, before the flow
    teardown: endUser        # runs after the flow, even if it stopped early
    flow:
      - call: pickProduct    # run a hook as a step
      - post:
          url: /orders
          json: { item: "{{ product }}" }
          before: sign       # may change the request just before it is sent (one name or a list)
          after: keepOrderId # sees the final response
```

```js
// hooks.js: an ES module; every exported function is a hook
export function sign(req, ctx) {
  // req = { method, url, headers, body }  (headers are lower-case; body is a string or null)
  req.headers['x-sig'] = stressr.hmacSha256Hex(env.API_SECRET, req.method + ' ' + req.body);
}
export async function keepOrderId(res, ctx) {
  // res = { status, headers, body }
  ctx.vars.orderId = JSON.parse(res.body).id;   // visible to later steps as {{ orderId }}
  if (res.status !== 201) ctx.fail('order not created');
  ctx.count('orders_created');
}
```

- A hook is `fn(ctx)`, or `fn(req, ctx)` / `fn(res, ctx)` for `before` / `after`. It can be `async`. A `before`
  hook may change `req` in place or return a new object. Changing `url` (absolute, or starting with `/`),
  `method`, `headers` or `body` all work. `body` must stay a string.
- `ctx.vars` holds the user's variables. Assigned numbers and booleans become text, objects become JSON text, and
  `null` removes a variable. `ctx.fail(msg)` counts a failed check. `ctx.count(name, n)` adds to a custom counter
  that is printed in the report, saved in result files and summed by `stressr merge`.
- Helpers: `stressr.sha256Hex`, `stressr.hmacSha256Hex(key, text)`, `stressr.base64Encode`, `stressr.base64Decode`,
  `stressr.uuid()`, the read-only `env` object (environment variables) and `console.log` (to stderr).
- The engine is QuickJS. There is no `require`, no `import` of other files, no timers, no network and no
  TypeScript. A hook that waits on something that never settles is reported as an error, and one that runs longer
  than 5 seconds is interrupted.
- A hook that throws counts as a hook error, fails the request it belonged to, and stops that user. The first
  20 distinct messages go to stderr. `stressr validate` loads the file and checks every function you refer to.
- Cost: about 50 microseconds per call on a laptop. Hook time counts toward the corrected latency of the step
  (it delays the intended schedule) but not toward service time. Because hooks can create any variable, the
  undefined-variable warnings are switched off when `config.hooks` is set.
- The cookie jar is added after `before` hooks run, so `req.headers` does not show a `Cookie` header.

## More scenario options

- `--environment <name>` (or `-e`) merges `config.environments.<name>` over `config`, so one file can describe
  several targets.
- `log: "message {{ var }}"` steps print to stderr. `formData` sends multipart bodies, and `fromFile` uploads are read
  once and shared by every virtual user.
- `expect` also accepts `matchesRegexp`. It tests the raw response text with Rust's regex syntax (no lookaround).
- `plugins.ensure` is accepted as another way to write `config.ensure` (`thresholds`, `maxErrorRate`, and the
  `min`/`max`/`median`/`p95`/`p99` shorthands). `plugins.expect` and `plugins.metrics-by-endpoint` are accepted and
  change nothing, since expectations and per-request breakdowns are always on. Other plugins are rejected.
- Durations understand `10min`, `2 hours` and `500ms`. A bare number is seconds; a unitless string such as `"10"`
  is rejected as ambiguous.
- Helpers: `$uuid` (one value per virtual user), `$randomNumber(min, max)`, `$randomString()` (10 characters) and
  `$randomString(length)`.
- `maxErrorRate` counts failed requests, not users that did not finish.

## Development

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --release
```

CI (`.github/workflows/ci.yml`) runs the same on Linux and Windows. Pushing a tag like `v0.1.0` builds
Linux and Windows binaries and attaches them to a GitHub release (`.github/workflows/release.yml`). On a Mac,
build from source with `cargo build --release -p stressr-cli`.

## Shared server and CI

Nobody has to run a load test from their laptop. `stressr serve` runs stressr as a service with a web dashboard,
a JSON API, run history, schedules and baseline comparison. Design and API: [stressr.dev/server-api](https://stressr.dev/server-api/).

```
stressr serve --data-dir ./stressr-data --listen 0.0.0.0:7070 --token $STRESSR_TOKEN \
  --allow-target staging.example.com
```

- It refuses to listen on a network address without a token. On `127.0.0.1` the token is optional.
- `--allow-target` (repeatable, `*.example.com` works) limits which hosts anyone can aim load at.
- One run at a time by default (`--max-concurrent`), because two load tests on one machine distort each other.
- Uploaded scenarios cannot use `hooks`, `payload` files or file uploads, since those read the server's disk.
- Docker: `STRESSR_TOKEN=change-me docker compose up -d --build` (see `docker-compose.yml`). The image has a health check and stops cleanly on SIGTERM. Running it on AWS: [stressr.dev/deploy-aws](https://stressr.dev/deploy-aws/).
- On another machine, without the source: `ghcr.io/<owner>/stressr` is published after the image passes a smoke test (see `.github/workflows/docker.yml`): `:edge` follows `main`, and a `v1.2.3` tag publishes `:1.2.3` and `:latest`. For a private package, `docker login ghcr.io` first, then `STRESSR_IMAGE=ghcr.io/<owner>/stressr:edge STRESSR_TOKEN=... docker compose up -d --no-build`. Without a registry: `docker save stressr -o stressr.tar` here and `docker load -i stressr.tar` there.
- Use HTTPS in front of it (a reverse proxy) on a real network. The token is one shared secret, not user accounts.

### Failing a release when it gets slower

Save a good run as the baseline, then compare each new run against it. This works without the server:

```
stressr run scenario.yml --json baseline.json -q        # once, on a good build
stressr run scenario.yml --json candidate.json -q       # on every release
stressr compare baseline.json candidate.json --max-p99-pct 20 --max-error-pts 1
```

`compare` exits 0 when within the limits, 1 when a limit is breached and 2 when it could not compare, so a CI
step fails the build. With the server, `GET /api/compare?run=<id>&max_p99_pct=20` compares a run with the
scenario's baseline and returns the verdict as JSON.

## Desktop app

`crates/stressr-ui` is a desktop app (built on GPUI) for running tests without the command line.

- **Quick test**: enter a site, then add requests (method, path, JSON body), headers, a rate, a duration and an optional
  ramp-up, plus pass criteria (max error rate, max p99). The app builds the scenario for you. Nothing to write by hand.
- **Scenario file**: open, validate and run a YAML scenario. Shows its phases and scenarios first. **Import HAR** turns a
  browser recording into a scenario.
- **Live dashboard**: throughput, p99, users and errors, with charts, and a Stop button that ends the run cleanly.
- **Report**: a pass/fail verdict, latency percentiles (corrected and service time), status codes, why requests failed
  (connection refused, DNS, timeout, TLS), per-request latency, and exports to JSON and CSV.
- **History and comparison**: every run is kept on your computer. Tick two runs to compare baseline against candidate.
- **Safety**: for any site that is not local you must confirm you own it or have permission to test it.

Run history and your last settings are stored in `%APPDATA%\stressr` (set `STRESSR_DATA_DIR` to move them).

It needs Rust 1.100 or newer, so it lives outside the main workspace:

```
cd crates/stressr-ui
cargo run --release
```

A Windows build (`stressr-ui.exe` and `stressr.exe`) is produced by the *Windows app* GitHub Actions workflow and
attached to each run as an artifact.

When a request gets no response at all, the command line report also lists the causes:

```
why requests failed (no response):
        60  connection refused
```

use std::time::Duration;
use stressr_script::*;

fn ok(src: &str) -> Parsed {
    match parse(src) {
        Ok(p) => p,
        Err(e) => panic!("expected success, got: {e}"),
    }
}

fn err(src: &str) -> String {
    match parse(src) {
        Ok(_) => panic!("expected an error"),
        Err(e) => e.to_string(),
    }
}

/// Wraps a flow in a minimal valid script.
fn script(flow: &str) -> String {
    format!(
        "config:\n  target: https://example.com\n  phases:\n    - duration: 10\n      arrivalRate: 5\nscenarios:\n  - flow:\n{flow}"
    )
}

#[test]
fn bundled_example_parses_cleanly() {
    let p = ok(include_str!("../../../examples/basic.yml"));
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    let s = &p.script;
    assert_eq!(s.config.phases.len(), 3);
    assert_eq!(s.scenarios.len(), 2);
    assert_eq!(s.scenarios[0].weight, 4);
    assert_eq!(s.total_duration(), Duration::from_secs(30 + 120 + 10));
    // ramp 5->50 over 30s = 825, then 50*120 = 6000
    assert_eq!(s.expected_arrivals(), 825.0 + 6000.0);
    assert_eq!(s.config.ensure.thresholds.len(), 2);
    assert_eq!(s.config.ensure.max_error_rate, Some(1.0));
    assert_eq!(s.config.timeout, Some(Duration::from_secs(10)));
}

#[test]
fn phase_kinds_and_duration_formats() {
    let p = ok("config:
  target: http://localhost:8080
  phases:
    - duration: 90
      arrivalRate: 10
    - duration: 1m
      arrivalCount: 600
    - duration: 500ms
      arrivalRate: 1
      rampTo: 0
    - pause: 1h
scenarios:
  - flow:
      - get: { url: / }
");
    let ph = &p.script.config.phases;
    assert_eq!(ph[0].duration, Duration::from_secs(90));
    assert_eq!(ph[0].kind, PhaseKind::Constant { rate: 10.0 });
    assert_eq!(ph[1].kind, PhaseKind::Count { count: 600 });
    assert_eq!(ph[2].duration, Duration::from_millis(500));
    assert_eq!(ph[2].kind, PhaseKind::Ramp { from: 1.0, to: 0.0 });
    assert_eq!(ph[3].kind, PhaseKind::Pause);
    assert_eq!(ph[3].duration, Duration::from_secs(3600));
}

#[test]
fn requests_bodies_and_loops() {
    let p = ok(&script(
        "      - post:
          url: /x
          headers: { x-id: 7 }
          form: { a: 1, b: two }
      - loop:
          - get: { url: /y }
          - think: 0.5
        count: 4
",
    ));
    let flow = &p.script.scenarios[0].flow;
    let Step::Request(r) = &flow[0] else { panic!() };
    assert_eq!(r.method, Method::Post);
    assert_eq!(r.headers["x-id"], "7");
    assert!(matches!(&r.body, Body::Form(f) if f["a"] == "1" && f["b"] == "two"));
    let Step::Loop { count, steps } = &flow[1] else { panic!() };
    assert_eq!(*count, 4);
    assert_eq!(steps.len(), 2);
    assert!(matches!(steps[1], Step::Think(d) if d == Duration::from_millis(500)));
}

#[test]
fn expectations_parse() {
    let p = ok(&script(
        "      - get:
          url: /x
          expect:
            - statusCode: [200, 201]
            - hasProperty: id
            - equals: [\"{{ a }}\", \"b\"]
",
    ));
    let Step::Request(r) = &p.script.scenarios[0].flow[0] else { panic!() };
    assert_eq!(r.expect[0], Expectation::StatusCode(vec![200, 201]));
    assert_eq!(r.expect[1], Expectation::HasProperty("id".into()));
    assert_eq!(r.expect[2], Expectation::Equals("{{ a }}".into(), "b".into()));
}

// ---- rejections -----------------------------------------------------------

#[test]
fn rejects_unknown_fields_with_location() {
    let e = err(&script("      - get: { url: /x, nmae: typo }\n"));
    assert!(e.contains("nmae") && e.contains("line"), "{e}");
}

#[test]
fn rejects_unsupported_features_clearly() {
    let e =
        err(&script("      - get: { url: /x }\n")
            .replace("scenarios:", "  plugins: { publish-metrics: [] }\nscenarios:"));
    assert!(e.contains("publish-metrics") && e.contains("not supported yet"), "{e}");

    let e = err(&script("      - function: doThing\n"));
    assert!(e.contains("function") && e.contains("not supported yet"), "{e}");

    let e = err(&script("      - get:\n          url: /x\n          beforeRequest: hook\n"));
    assert!(e.contains("beforeRequest") && e.contains("flow[0].get"), "{e}");

    let e = err(&script("      - loop:\n          - get: { url: /x }\n        over: [1,2]\n"));
    assert!(e.contains("over"), "{e}");
}

#[test]
fn rejects_bad_phases() {
    let base = |phase: &str| {
        format!("config:\n  target: https://a.io\n  phases:\n    - {phase}\nscenarios:\n  - flow:\n      - get: {{ url: / }}\n")
    };
    assert!(err(&base("duration: 10")).contains("needs `arrivalRate`"));
    assert!(err(&base("duration: 10\n      arrivalRate: 5\n      arrivalCount: 9")).contains("not both"));
    assert!(err(&base("duration: 10\n      rampTo: 5")).contains("rampTo"));
    assert!(err(&base("arrivalRate: 5")).contains("`duration` is required"));
    assert!(err(&base("duration: 0\n      arrivalRate: 5")).contains("greater than zero"));
    assert!(err(&base("duration: 10\n      arrivalRate: 0")).contains("greater than zero"));
    assert!(err(&base("duration: soon\n      arrivalRate: 5")).contains("invalid duration"));
    assert!(err(&base("pause: 5\n      arrivalRate: 5")).contains("pause"));
    assert!(err(&base("duration: 5\n      arrivalRate: 5\n      maxVusers: 3")).contains("maxVusers"));
}

#[test]
fn rejects_bad_structure() {
    assert!(err("config:\n  target: ftp://x\n  phases: []\nscenarios: []\n").contains("config.target"));
    assert!(err("config:\n  target: https://x.io\n  phases: []\nscenarios: []\n").contains("config.phases"));
    assert!(err(
        "config:\n  target: https://x.io\n  phases:\n    - duration: 1\n      arrivalRate: 1\nscenarios: []\n"
    )
    .contains("scenarios"));
    assert!(err(&script("      - think: 1\n        get: { url: / }\n")).contains("only one action"));
    assert!(err(&script("      - {}\n")).contains("needs one of"));
    assert!(err(&script("      - get: { url: / }\n        count: 2\n")).contains("only valid together with `loop`"));
    assert!(err(&script("      - get: { url: ../x }\n")).contains("must be an absolute URL"));
    assert!(err(&script("      - post: { url: /x, json: {a: 1}, body: hi }\n")).contains("only one of"));
    assert!(err("config:\n  target: https://x.io\n  phases:\n    - duration: 1\n      arrivalRate: 1\nscenarios:\n  - weight: 0\n    flow:\n      - get: { url: / }\n")
        .contains("weight"));
}

#[test]
fn rejects_bad_capture_and_expect() {
    assert!(err(&script("      - get:\n          url: /x\n          capture: { json: id, as: a }\n"))
        .contains("must start with `$`"));
    assert!(err(&script("      - get:\n          url: /x\n          capture: { json: $.a, header: x, as: a }\n"))
        .contains("exactly one"));
    assert!(err(&script("      - get:\n          url: /x\n          capture: { regex: \"(\", as: a }\n"))
        .contains("regular expression"));
    assert!(err(&script("      - get:\n          url: /x\n          capture: { json: $.a, group: 1, as: a }\n"))
        .contains("`group`"));
    assert!(err(&script("      - get:\n          url: /x\n          expect: [{ statusCode: 999 }]\n"))
        .contains("status code"));
    assert!(err(&script("      - get:\n          url: /x\n          expect: [{ cdnHit: true }]\n"))
        .contains("not supported yet"));
}

#[test]
fn rejects_bad_ensure() {
    let with = |ens: &str| {
        format!("config:\n  target: https://x.io\n  phases:\n    - duration: 1\n      arrivalRate: 1\n  ensure:\n{ens}scenarios:\n  - flow:\n      - get: {{ url: / }}\n")
    };
    assert!(err(&with("    thresholds:\n      - vusers.failed: 0\n")).contains("not supported"));
    assert!(err(&with("    thresholds:\n      - http.response_time.p42: 5\n")).contains("unknown latency metric"));
    assert!(err(&with("    maxErrorRate: 250\n")).contains("between 0 and 100"));
}

#[test]
fn rejects_malformed_yaml_and_templates() {
    assert!(parse("config: [unclosed").is_err());
    assert!(err(&script("      - get: { url: \"/x/{{ id\" }\n")).contains("unterminated"));
}

// ---- warnings -------------------------------------------------------------

#[test]
fn warns_on_undefined_variables_only() {
    let p = ok(&script("      - get: { url: \"/a/{{ nope }}/{{ $uuid }}/{{ $randomNumber(1,2) }}\" }\n"));
    assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
    assert!(p.warnings[0].contains("nope") && p.warnings[0].contains("scenarios[0].flow[0]"));
}

#[test]
fn captured_and_configured_variables_are_known_but_scoped_per_scenario() {
    let p = ok("config:
  target: https://x.io
  phases:
    - duration: 1
      arrivalRate: 1
  variables:
    region: eu
scenarios:
  - flow:
      - get:
          url: /a
          capture: { json: $.id, as: id }
      - get: { url: \"/b/{{ id }}/{{ region }}\" }
  - flow:
      - get: { url: \"/c/{{ id }}\" }
");
    // `id` is defined in scenario 0 only, so exactly one warning, in scenario 1.
    assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
    assert!(p.warnings[0].contains("scenarios[1]"), "{:?}", p.warnings);
}

// ---- environments, plugins, durations -------------------------------------------------

const ENV_SCRIPT: &str = r#"
config:
  environments:
    staging:
      target: https://staging.example.com
      phases:
        - duration: 2min
          arrivalRate: 5
    prod:
      target: https://example.com
      phases:
        - arrivalRate: 50
scenarios:
  - flow:
      - get:
          url: /
"#;

#[test]
fn environment_is_merged_over_config() {
    use stressr_script::parse_with_environment;
    let p = parse_with_environment(ENV_SCRIPT, Some("staging")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(p.script.config.target, "https://staging.example.com");
    assert_eq!(p.script.config.phases.len(), 1);
}

#[test]
fn environment_without_selection_is_ignored_with_a_note() {
    // no target/phases outside the environments, so it cannot run, but the note must name them
    let err = stressr_script::parse(ENV_SCRIPT).unwrap_err().to_string();
    assert!(err.contains("target") || err.contains("phases"), "{err}");
}

#[test]
fn unknown_environment_lists_the_known_ones() {
    let err = stressr_script::parse_with_environment(ENV_SCRIPT, Some("qa")).unwrap_err().to_string();
    assert!(err.contains("qa") && err.contains("staging") && err.contains("prod"), "{err}");
}

#[test]
fn environment_override_merges_phases_by_index_like_lodash() {
    let src = r#"
config:
  target: http://localhost:1
  phases:
    - duration: 10
      arrivalRate: 1
    - duration: 20
      arrivalRate: 2
  environments:
    fast:
      phases:
        - arrivalRate: 100
scenarios:
  - flow:
      - get:
          url: /
"#;
    let p = stressr_script::parse_with_environment(src, Some("fast")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(p.script.config.phases.len(), 2, "second phase kept");
    let again = stressr_script::parse(src).unwrap();
    assert_eq!(again.script.config.phases.len(), 2);
    assert!(again.warnings.iter().any(|w| w.contains("environments")), "{:?}", again.warnings);
}

#[test]
fn selecting_environment_on_script_without_any_is_an_error() {
    let src = "config:\n  target: http://localhost:1\n  phases:\n    - duration: 1\n      arrivalRate: 1\nscenarios:\n  - flow:\n      - get:\n          url: /\n";
    assert!(stressr_script::parse_with_environment(src, Some("x")).is_err());
}

#[test]
fn noop_plugins_are_accepted_and_others_rejected() {
    let base = |plugins: &str| {
        format!("config:\n  target: http://localhost:1\n  phases:\n    - duration: 1\n      arrivalRate: 1\n  plugins:\n{plugins}\nscenarios:\n  - flow:\n      - get:\n          url: /\n")
    };
    assert!(stressr_script::parse(&base("    expect: {}\n    metrics-by-endpoint:")).is_ok());
    assert!(stressr_script::parse(&base("    expect:\n      reportFailuresAsErrors: true")).is_ok());
    let e = stressr_script::parse(&base("    publish-metrics: []")).unwrap_err().to_string();
    assert!(e.contains("publish-metrics") && e.contains("not supported"), "{e}");
    let e =
        stressr_script::parse(&base("    metrics-by-endpoint:\n      stripQueryString: true")).unwrap_err().to_string();
    assert!(e.contains("stripQueryString"), "{e}");
}

#[test]
fn phase_durations_accept_unit_suffixes() {
    let src = |d: &str| {
        format!("config:\n  target: http://localhost:1\n  phases:\n    - duration: {d}\n      arrivalRate: 1\nscenarios:\n  - flow:\n      - get:\n          url: /\n")
    };
    let secs =
        |d: &str| stressr_script::parse(&src(d)).unwrap_or_else(|e| panic!("{e}")).script.config.phases[0].duration;
    assert_eq!(secs("10min").as_secs(), 600);
    assert_eq!(secs("90").as_secs(), 90);
    assert_eq!(secs("\"2 hours\"").as_secs(), 7200);
    assert!(stressr_script::parse(&src("\"10\"")).unwrap_err().to_string().contains("ambiguous"));
}

#[test]
fn http_options_parse_with_defaults() {
    let base = |http: &str, req: &str| {
        format!("config:\n  target: http://localhost:1\n  phases:\n    - duration: 1\n      arrivalRate: 1\n{http}scenarios:\n  - flow:\n      - get:\n          url: /\n{req}")
    };
    let d = ok(&base("", "")).script.config.http;
    assert!(d.follow_redirects && d.cookies && !d.http2);
    assert_eq!(d.max_redirects, 10);

    let p = ok(&base(
        "  http:\n    followRedirect: false\n    maxRedirects: 3\n    cookies: false\n    http2: true\n",
        "          followRedirect: false\n          cookie: { a: \"{{ $uuid }}\" }\n",
    ));
    let h = p.script.config.http;
    assert!(!h.follow_redirects && !h.cookies && h.http2);
    assert_eq!(h.max_redirects, 3);
    let Step::Request(r) = &p.script.scenarios[0].flow[0] else { panic!() };
    assert_eq!(r.follow_redirect, Some(false));
    assert!(r.cookie.contains_key("a"));

    assert!(err(&base("  http:\n    maxRedirects: 99\n", "")).contains("maxRedirects"));
    assert!(err(&base("  http:\n    bogus: 1\n", "")).contains("bogus"));
}

#[test]
fn log_steps_and_regexp_expectations_and_form_data_parse() {
    let p = ok(&script(
        "      - log: \"hello {{ who }}\"\n      - get:\n          url: /x\n          expect:\n            - matchesRegexp: \"^a+$\"\n      - post:\n          url: /up\n          formData:\n            name: Art\n            doc: { fromFile: \"./f/{{ who }}.txt\" }\n",
    )
    .replace("scenarios:", "  variables: { who: ann }\nscenarios:"));
    let flow = &p.script.scenarios[0].flow;
    assert!(matches!(&flow[0], Step::Log(m) if m == "hello {{ who }}"));
    let Step::Request(r) = &flow[1] else { panic!() };
    assert_eq!(r.expect, vec![Expectation::MatchesRegexp("^a+$".into())]);
    let Step::Request(r) = &flow[2] else { panic!() };
    let Body::Multipart(parts) = &r.body else { panic!("{:?}", r.body) };
    assert!(matches!(parts.get("doc"), Some(FormPart::File(f)) if f == "./f/{{ who }}.txt"));

    // bad inputs
    assert!(err(&script("      - get:\n          url: /x\n          expect: [{ matchesRegexp: \"(\" }]\n"))
        .contains("regular expression"));
    assert!(err(&script("      - post:\n          url: /x\n          json: {}\n          formData: { a: b }\n"))
        .contains("only one of"));
    assert!(err(&script("      - post:\n          url: /x\n          formData: {}\n")).contains("at least one field"));
    assert!(err(&script("      - log: hi\n        think: 1\n")).contains("only one action"));
}

#[test]
fn ensure_plugin_maps_to_ensure_checks() {
    let with = |plugin: &str, ensure: &str| {
        format!("config:\n  target: http://localhost:1\n  phases:\n    - duration: 1\n      arrivalRate: 1\n  plugins:\n    ensure:\n{plugin}\n{ensure}scenarios:\n  - flow:\n      - get: {{ url: / }}\n")
    };
    let e = ok(&with("      p99: 500\n      median: 50\n      maxErrorRate: 2\n      thresholds:\n        - http.response_time.p95: 300", "")).script.config.ensure;
    assert_eq!(e.max_error_rate, Some(2.0));
    let mut got: Vec<_> = e.thresholds.iter().map(|t| (format!("{:?}", t.metric), t.max_ms)).collect();
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(got, vec![("Median".into(), 50.0), ("P95".into(), 300.0), ("P99".into(), 500.0)]);

    // `config.ensure` wins over the plugin
    let e = ok(&with("      p99: 500", "  ensure:\n    maxErrorRate: 7\n")).script.config.ensure;
    assert_eq!(e.max_error_rate, Some(7.0));
    assert!(e.thresholds.is_empty());

    assert!(ok(&with("      {}", "")).script.config.ensure.thresholds.is_empty());
    assert!(err(&with("      conditions: []", "")).contains("conditions"));
}

#[test]
fn hooks_parse_and_are_cross_checked() {
    let src = |extra_cfg: &str, scenario: &str| {
        format!("config:\n  target: http://localhost:1\n{extra_cfg}  phases:\n    - duration: 1\n      arrivalRate: 1\nscenarios:\n{scenario}")
    };
    let flow = "  - setup: [a, b]\n    teardown: c\n    flow:\n      - call: d\n      - get: { url: '/{{ made_by_hook }}', before: e, after: [f, g] }\n";
    let p = ok(&src("  hooks: ./h.js\n", flow));
    assert!(p.warnings.is_empty(), "hooks can create any variable: {:?}", p.warnings);
    let names: Vec<_> = p.script.hook_names().into_iter().collect();
    assert_eq!(names, ["a", "b", "c", "d", "e", "f", "g"]);
    assert_eq!(p.script.scenarios[0].setup, ["a", "b"]);

    assert!(err(&src("", flow)).contains("config.hooks"));
    assert!(err(&src("  hooks: ./h.ts\n", flow)).contains(".js"));
    assert!(err(&src("  hooks: ./h.js\n", "  - flow:\n      - call: 'not a name'\n")).contains("function name"));
    assert!(
        err(&src("  hooks: ./h.js\n", "  - flow:\n      - call: x\n        think: 1\n")).contains("only one action")
    );
    // without hooks, undefined variables still warn
    assert!(!ok(&src("", "  - flow:\n      - get: { url: '/{{ nope }}' }\n")).warnings.is_empty());
}

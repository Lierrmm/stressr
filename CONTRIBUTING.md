# Contributing

Bug reports, fixes and ideas are welcome. stressr is maintained in spare time, so replies may take a while.

## Building and checking

You need a recent stable Rust toolchain.

```
cargo build --release -p stressr-cli
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --release --locked
```

These are the same checks CI runs, on Linux and Windows. Please run them before opening a pull request.

The desktop app in `crates/stressr-ui` is a separate workspace with its own lockfile and needs a newer Rust
toolchain than the rest (it uses GPUI). Build it from that folder with `cargo build --release`.

## Pull requests

- Keep a pull request to one change, and say what it fixes or adds.
- Add a test when you fix a bug or add behaviour.
- If a change affects what people see (the report, the dashboard, the YAML format), say so in the description.
- Do not add claims to the README or documentation that you have not checked. This project says what it has
  tested, and what it has not.

## Reporting a problem

Open an issue with the stressr version (`stressr --version`), your operating system, the scenario file if you can
share it, and what you expected compared with what happened.

## Licence

stressr is licensed under Apache-2.0. By contributing, you agree that your contribution is licensed the same way.
There is no contributor agreement to sign.

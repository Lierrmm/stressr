# stressr server: docker build -t stressr . && docker run -p 7070:7070 -e STRESSR_TOKEN=change-me -v stressr-data:/data stressr
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/stressr-metrics crates/stressr-metrics
COPY crates/stressr-script crates/stressr-script
COPY crates/stressr-engine crates/stressr-engine
COPY crates/stressr-server crates/stressr-server
COPY crates/stressr-cli crates/stressr-cli
# the desktop app has its own workspace and is not part of this image
RUN sed -i '/^exclude/d' Cargo.toml && cargo build --release -p stressr-cli

FROM debian:bookworm-slim
RUN useradd --system --create-home --uid 10001 stressr && mkdir /data && chown stressr /data
COPY --from=build /src/target/release/stressr /usr/local/bin/stressr
USER stressr
VOLUME /data
EXPOSE 7070
# The server refuses to listen on a network address without a token: set STRESSR_TOKEN.
HEALTHCHECK --interval=15s --timeout=5s --start-period=5s --retries=3 CMD ["stressr", "healthcheck", "--port", "7070"]
ENTRYPOINT ["stressr", "serve", "--data-dir", "/data", "--listen", "0.0.0.0:7070"]

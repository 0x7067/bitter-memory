FROM rust:bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
# Keep dependencies and compiled crates across source edits.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo clean --release -p bitter-memory && cargo build --locked --release \
    && strip -o /tmp/bm target/release/bm

FROM debian:bookworm-slim
RUN groupadd --system --gid 8420 bm && useradd --system --uid 8420 --gid bm --home-dir /data bm && install -d -o bm -g bm /data
COPY --from=build /tmp/bm /usr/local/bin/bm
USER bm
ENV HOME=/data BM_DB_PATH=/data/memory.db
VOLUME ["/data"]
EXPOSE 8420
ENTRYPOINT ["bm"]
CMD ["serve","--bind","0.0.0.0:8420"]

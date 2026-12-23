FROM debian:trixie-slim AS build
# Blood 0.0.19 asks for Clang 16, but what it generates needs 18 or later.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates clang-19 curl git lld-19 && rm -rf /var/lib/apt/lists/*
ENV BLOOD_CC=clang-19 PATH=/opt/blood:$PATH
ARG TARGETARCH
# Blood is pre-alpha and changes without notice, so the version and its checksum are fixed.
RUN set -eu; case "$TARGETARCH" in \
      amd64) arch=x86_64 sum=1ed9c1a22f26a5de04901a0cd2ac4e5dc86fc74dc1151231d30cc01f88a1b9c8 ;; \
      arm64) arch=arm64 sum=248d179c4d42c238a05ab8508b5de2c9ee32782290532274e8056393e46d1e90 ;; \
      *) echo "Blood has no build for $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/blood.tar.gz "https://github.com/anomalyco/blood/releases/download/v0.0.19/blood-0.0.19-linux-$arch.tar.gz"; \
    echo "$sum  /tmp/blood.tar.gz" | sha256sum -c -; \
    mkdir /opt/blood; tar -xzf /tmp/blood.tar.gz -C /opt/blood; rm /tmp/blood.tar.gz
WORKDIR /src
COPY package.blood package.lock workspace.blood ./
COPY vendor ./vendor
COPY tests/contract ./tests/contract
RUN blood pkg fetch
COPY src ./src
RUN blood build --release bm.main -o /tmp/bm

FROM debian:trixie-slim
# curl reaches a summarizer model behind https.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
RUN groupadd --system --gid 8420 bm && useradd --system --uid 8420 --gid bm --home-dir /data bm && install -d -o bm -g bm /data
COPY --from=build /tmp/bm /usr/local/bin/bm
USER bm
ENV HOME=/data BM_DB_PATH=/data/memory.db
VOLUME ["/data"]
EXPOSE 8420
ENTRYPOINT ["bm"]
CMD ["serve","--bind","0.0.0.0:8420"]

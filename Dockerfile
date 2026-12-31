FROM debian:trixie-slim AS build
# Blood 0.0.28 asks for Clang 16, but what it generates needs 18 or later.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates clang-19 curl git lld-19 && rm -rf /var/lib/apt/lists/*
ENV BLOOD_CC=clang-19 PATH=/opt/blood:$PATH
ARG TARGETARCH
# Blood is pre-alpha and changes without notice, so the version and its checksum are fixed.
RUN set -eu; case "$TARGETARCH" in \
      amd64) arch=x86_64 sum=6722f48ec0407017595c0539682077132385607710f1657e3766884a6483365b ;; \
      arm64) arch=arm64 sum=657610f36a2c0b04148a651f2f1308f58ef304e11f2991a4b7e0ad2207db1bce ;; \
      *) echo "Blood has no build for $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/blood.tar.gz "https://github.com/anomalyco/blood/releases/download/v0.0.28/blood-0.0.28-linux-$arch.tar.gz"; \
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

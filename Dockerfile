FROM debian:trixie-slim AS build
# Blood 0.0.26 asks for Clang 16, but what it generates needs 18 or later.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates clang-19 curl git lld-19 && rm -rf /var/lib/apt/lists/*
ENV BLOOD_CC=clang-19 PATH=/opt/blood:$PATH
ARG TARGETARCH
# Blood is pre-alpha and changes without notice, so the version and its checksum are fixed.
RUN set -eu; case "$TARGETARCH" in \
      amd64) arch=x86_64 sum=48d8559540831112ae35d5699db990eec5176566eee8e3ac29505fd34e62c1e6 ;; \
      arm64) arch=arm64 sum=5dfb7513c951b806aa32caf6c2bfedefd07e509571634624f5f27062ad219870 ;; \
      *) echo "Blood has no build for $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/blood.tar.gz "https://github.com/anomalyco/blood/releases/download/v0.0.26/blood-0.0.26-linux-$arch.tar.gz"; \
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

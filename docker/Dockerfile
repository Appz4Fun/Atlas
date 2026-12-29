# syntax=docker/dockerfile:1
# Pass private Git dependency access as a BuildKit secret, either a GitHub token:
#   GITHUB_TOKEN=... docker buildx build -f docker/Dockerfile --secret id=github_token,env=GITHUB_TOKEN -t atlas .
# or the CI deploy keys (base64 JSON map repo -> read-only SSH key):
#   docker buildx build -f docker/Dockerfile --secret id=deps_keys,src=deps_keys.b64 -t atlas .
# Keep in step with rust-toolchain.toml.
FROM rust:1.100-slim-trixie AS build-base
RUN apt-get update && apt-get install -y --no-install-recommends \
    git jq openssh-client build-essential pkg-config libdbus-1-dev ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_NET_GIT_FETCH_WITH_CLI=true
WORKDIR /src

# Fetch locked crates and git dependencies into the stage filesystem (not a BuildKit cache mount,
# which ephemeral runner pods lose and --cache-to=type=registry never exports).
FROM build-base AS deps-fetch
ARG CI_CACHE_URL=""
COPY Cargo.toml Cargo.lock build.rs ./
COPY .cargo ./.cargo
COPY vendor ./vendor
COPY src/release-name ./src/release-name
RUN mkdir -p src && printf 'fn main() {}\n' > src/main.rs && touch src/lib.rs
# With deps_keys, the keys live in a temp dir only for `cargo fetch` and are removed before exiting.
RUN --mount=type=secret,id=github_token,required=false \
    --mount=type=secret,id=deps_keys,required=false \
    if [ -n "$CI_CACHE_URL" ] && curl -fsS --connect-timeout 2 --max-time 4 "$CI_CACHE_URL/healthz" >/dev/null 2>&1; then \
      mkdir -p /usr/local/cargo && \
      printf '[source.crates-io]\nreplace-with = "ci-cache"\n\n[source.ci-cache]\nregistry = "sparse+%s/crates-index/"\n' "$CI_CACHE_URL" > /usr/local/cargo/config.toml && \
      export CARGO_NET_RETRY=10 CARGO_HTTP_LOW_SPEED_LIMIT=50000 CARGO_HTTP_TIMEOUT=15; \
    fi && \
    if [ -s /run/secrets/github_token ]; then \
      GIT_CONFIG_COUNT=2 \
      GIT_CONFIG_KEY_0="http.version" \
      GIT_CONFIG_VALUE_0="HTTP/1.1" \
      GIT_CONFIG_KEY_1="url.https://x-access-token:$(cat /run/secrets/github_token)@github.com/.insteadOf" \
      GIT_CONFIG_VALUE_1="https://github.com/" \
      cargo fetch --locked; \
    elif [ -s /run/secrets/deps_keys ]; then \
      keys="$(mktemp -d)" && chmod 700 "$keys" && \
      trap 'rm -rf "$keys"' EXIT && \
      printf 'Host *\n  HostName github.com\n  BatchMode yes\n  IdentitiesOnly yes\n  StrictHostKeyChecking yes\n  UserKnownHostsFile %s/known_hosts\n' "$keys" > "$keys/tail" && \
      echo 'github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl' > "$keys/known_hosts" && \
      for repo in nntp-rs par-rs zipfast; do \
        base64 -d /run/secrets/deps_keys | jq -erj --arg key "$repo" '.[$key]' > "$keys/$repo" && chmod 600 "$keys/$repo" && \
        printf 'Host %s\n  IdentityFile %s/%s\n' "$repo" "$keys" "$repo" >> "$keys/config" && \
        for owner in Appz4Fun xbmc4lyfe; do \
          git config --file "$keys/gitconfig" --add "url.ssh://git@$repo/Appz4Fun/$repo.insteadOf" "https://github.com/$owner/$repo"; \
        done || exit 1; \
      done && \
      cat "$keys/tail" >> "$keys/config" && \
      git config --file "$keys/gitconfig" http.version HTTP/1.1 && \
      GIT_CONFIG_GLOBAL="$keys/gitconfig" GIT_SSH_COMMAND="ssh -F $keys/config" cargo fetch --locked; \
      status=$?; rm -rf "$keys"; trap - EXIT; [ "$status" -eq 0 ] || exit "$status"; \
    else \
      echo "ERROR: build requires secret github_token or deps_keys to fetch private Git dependencies" >&2; \
      exit 1; \
    fi

# Precompile all third-party, path, and git dependencies into /src/target/release/deps so source-only
# changes in src/ or assets/ reuse the registry-cached dependency layer.
FROM deps-fetch AS deps-build
ARG CARGO_BUILD_JOBS=4
RUN cargo build --release --locked --offline && \
    rm -rf target/release/atlas target/release/atlas.d \
           target/release/deps/atlas* target/release/deps/libatlas* \
           target/release/.fingerprint/atlas-* \
           target/release/build/atlas-*

FROM deps-build AS build
ARG CARGO_BUILD_JOBS=4
COPY assets ./assets
COPY data ./data
COPY src ./src
ARG ATLAS_BUILD_VERSION=""
ARG ATLAS_GIT_SHA=""
ARG ATLAS_GIT_SHORT_SHA=""
ENV ATLAS_BUILD_VERSION=${ATLAS_BUILD_VERSION} \
    ATLAS_GIT_SHA=${ATLAS_GIT_SHA} \
    ATLAS_GIT_SHORT_SHA=${ATLAS_GIT_SHORT_SHA}
RUN touch build.rs src/main.rs src/lib.rs && \
    cargo build --release --locked --offline && \
    install -m755 target/release/atlas /atlas

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates libdbus-1-3 python3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -u 10010 -m atlas \
    && mkdir -p /app/data \
    && chown -R atlas:atlas /app
COPY scripts/window_stage.py scripts/overview_recover.py /usr/local/lib/atlas/
COPY --from=build /atlas /usr/local/bin/atlas
COPY docker/docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
RUN chmod +x /usr/local/bin/docker-entrypoint.sh

ENV ATLAS_HOME=/app/data \
    ATLAS_NO_KEYRING=1

WORKDIR /app
VOLUME ["/app/data"]

ENTRYPOINT ["docker-entrypoint.sh"]

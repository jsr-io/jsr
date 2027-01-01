FROM rust:1.99.1-bookworm AS rust
RUN apt-get update && apt-get install -y --no-install-recommends python3 && rm -rf /var/lib/apt/lists/*
RUN rustup target add wasm32-unknown-emscripten && cargo install worker-build@0.9.0 --locked
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/root/.cache/worker-build \
    --mount=type=cache,target=/src/target \
    (cd api && ../tools/build-worker.sh) \
    && (cd tasks && ../tools/build-worker.sh) \
    && cargo build --release -p registry_api \
    && cp target/release/registry_api /usr/local/bin/

FROM denoland/deno:2.9.8 AS deno
WORKDIR /src
COPY . .
RUN cd lb && deno task build
RUN cd frontend && deno install && deno task build

FROM node:24-bookworm-slim AS workerd
WORKDIR /workerd
RUN npm install workerd@1.20261229.1 && cp node_modules/@cloudflare/workerd-linux-*/bin/workerd /usr/local/bin/

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=workerd /usr/local/bin/workerd /usr/local/bin/
COPY --from=rust /usr/local/bin/registry_api /usr/local/bin/
WORKDIR /app
COPY --from=rust /src/api/build api/build
COPY --from=rust /src/tasks/build tasks/build
COPY --from=deno /src/lb/dist lb/dist
COPY --from=deno /src/frontend/_fresh/worker.js frontend/_fresh/
COPY --from=deno /src/frontend/_fresh/server/yoga-ZMNYPE6Z.wasm /src/frontend/_fresh/server/resvg-LFIOYO65.wasm frontend/_fresh/server/
COPY --from=deno /src/frontend/_fresh/client frontend/_fresh/client
COPY frontend/_headers frontend/
COPY selfhost/config.capnp selfhost/queues.json selfhost/crons.json selfhost/entrypoint.sh selfhost/
WORKDIR /app/selfhost
EXPOSE 8787
ENTRYPOINT ["./entrypoint.sh"]

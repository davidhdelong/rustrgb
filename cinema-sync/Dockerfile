FROM rust:1-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY web ./web
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg mesa-vulkan-drivers \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data && chown 10001:10001 /data
COPY --from=build /build/target/release/rustrgb-cinema-sync /usr/local/bin/cinema-sync
WORKDIR /data
ENV CINEMA_SYNC_CONFIG=/data/config.json
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["cinema-sync"]

FROM rust:1-trixie AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock regions.json ./
COPY public/brand/mark.js ./public/brand/mark.js
COPY src ./src
RUN cargo test --locked --release && cargo build --locked --release

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends fonts-dejavu-core && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /build/target/release/esvitlo-rust /usr/local/bin/esvitlo-rust
COPY public ./public
USER 65534:65534
ENV ESVITLO_BIND=0.0.0.0:3000 ESVITLO_SNAPSHOTS=/snapshots
EXPOSE 3000
CMD ["esvitlo-rust"]

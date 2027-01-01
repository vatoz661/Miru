FROM rust:1.85-slim AS builder
WORKDIR /app
COPY Cargo.toml ./
COPY shared ./shared
COPY server ./server
RUN mkdir -p client/src && echo "fn main() {}" > client/src/main.rs && printf '[package]\nname = "izleme-client"\nversion = "0.1.0"\nedition = "2021"\n' > client/Cargo.toml
RUN cargo build --release -p izleme-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/izleme-server /usr/local/bin/izleme-server
ENV PORT=8080
EXPOSE 8080
CMD ["izleme-server"]

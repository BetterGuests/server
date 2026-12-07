FROM rust:1.94-slim-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN useradd --system --no-create-home agent
COPY --from=build /app/target/release/agent-service /usr/local/bin/agent-service
USER agent
CMD ["agent-service"]

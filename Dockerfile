FROM rust:1-trixie AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot
LABEL org.opencontainers.image.source=https://github.com/daniel100097/a2h-mcp
COPY --from=build /app/target/release/a2h-mcp /usr/local/bin/
# Inside the container only. Publish the port on 127.0.0.1, see README.
ENV A2H_ADDR=0.0.0.0:7424
EXPOSE 7424
STOPSIGNAL SIGINT
# The log is written to the home directory, which is also the working directory.
VOLUME /home/nonroot
ENTRYPOINT ["a2h-mcp"]

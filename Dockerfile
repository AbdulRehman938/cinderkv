# The CinderKV image for users. README.md shows how to run it.

# ---- Build. Nothing of this part ends up in the final image. ----
FROM rust:1-slim-trixie AS build
# Exactly the version that the tests use.
RUN rustup toolchain install 1.101.0 --profile minimal && rustup default 1.101.0
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked
# A new volume gets the owner of this folder.
RUN mkdir /data

# ---- The final image: no shell, no package manager, no root user. ----
FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /build/target/release/cinderkv /usr/local/bin/cinderkv
COPY --from=build --chown=nonroot:nonroot /data /data
VOLUME /data
EXPOSE 6379
# Inside a container, 127.0.0.1 would be out of reach even for this computer.
# Who can connect is decided by "docker run -p". Always write the address there,
# as in "-p 127.0.0.1:6379:6379": there is no password.
#
# In this form the server is process 1 and gets the signal of "docker stop".
ENTRYPOINT ["/usr/local/bin/cinderkv", "--bind", "0.0.0.0"]
CMD ["--log-file", "/data/cinderkv.log"]
